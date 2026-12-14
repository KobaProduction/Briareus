//! Shared bounded JSON transport for provider Hands.
//! No automatic redirects: provider/service credentials must not follow 3xx to another host.
use std::time::Duration;

use reqwest::{
    Client, Method, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::Value;

use crate::errors::HandError;

const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// A route is assembled from path segments, never a caller-provided absolute URL.
/// Opaque selectors (GitLab namespace/project paths) are percent-encoded as
/// one segment; they cannot change the configured origin or API prefix.
#[derive(Clone, Copy)]
pub enum ApiSegment<'a> {
    Literal(&'a str),
    Opaque(&'a str),
}

pub struct JsonResponse {
    pub status: u16,
    pub body: Value,
    pub next_page: String,
    pub total: Option<i64>,
    pub total_pages: Option<i64>,
}

/// Allowlisted response metadata; never exposes authentication headers or bodies.
pub struct HttpObservation {
    pub status: u16,
    pub resource: String,
    pub limit: Option<i64>,
    pub remaining: Option<i64>,
    pub used: Option<i64>,
    pub reset_epoch: Option<i64>,
    pub retry_after: Option<i64>,
    pub request_id: Option<String>,
}
type Observer = std::sync::Arc<dyn Fn(HttpObservation) + Send + Sync>;
#[derive(Clone)]
pub struct JsonHttp {
    client: Client,
    origin: Url,
    auth: Option<(HeaderName, HeaderValue)>,
    observer: Option<Observer>,
    provider_scope: Option<&'static str>,
    provisioning: Option<(&'static str, &'static str)>,
}

fn provider_origin(origin: &str) -> Result<Url, HandError> {
    let url = Url::parse(origin).map_err(|_| HandError::Configuration)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(HandError::Configuration);
    }
    Ok(url)
}

fn with_trusted_ca(
    builder: reqwest::ClientBuilder,
    pem: Option<&str>,
) -> Result<reqwest::ClientBuilder, HandError> {
    let Some(pem) = pem.filter(|pem| !pem.is_empty()) else {
        return Ok(builder);
    };
    let pem = pem.replace("\\n", "\n");
    let certificate =
        reqwest::Certificate::from_pem(pem.as_bytes()).map_err(|_| HandError::Configuration)?;
    Ok(builder.add_root_certificate(certificate))
}

fn provider_client(
    verify_tls: bool,
    ca_cert_pem: Option<&str>,
    headers: HeaderMap,
) -> Result<Client, HandError> {
    let builder = Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(8))
        .pool_max_idle_per_host(4)
        .default_headers(headers)
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .danger_accept_invalid_certs(!verify_tls);
    with_trusted_ca(builder, ca_cert_pem)?
        .build()
        .map_err(|_| HandError::Configuration)
}

fn observation_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn safe_observation_field(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":-_".contains(&byte))
}

fn observed_request_id(headers: &HeaderMap) -> Option<String> {
    observation_header(headers, "x-github-request-id")
        .or_else(|| observation_header(headers, "x-request-id"))
        .filter(|value| safe_observation_field(value))
        .map(str::to_owned)
}

fn observed_nonnegative(headers: &HeaderMap, key: &str) -> Option<i64> {
    observation_header(headers, key)
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| *value >= 0)
}

fn observed_number(headers: &HeaderMap, primary: &str, fallback: &str) -> Option<i64> {
    observed_nonnegative(headers, primary).or_else(|| observed_nonnegative(headers, fallback))
}

fn observed_rate_fields(observation: &HttpObservation) -> [(&'static str, Option<i64>); 5] {
    [
        ("limit", observation.limit),
        ("remaining", observation.remaining),
        ("used", observation.used),
        ("reset_epoch", observation.reset_epoch),
        ("retry_after_seconds", observation.retry_after),
    ]
}

fn quota_diagnostic(observation: &HttpObservation) -> &'static str {
    if matches!(observation.status, 403 | 429) && observation.remaining == Some(0) {
        "; reported quota exhausted"
    } else if observation.status == 403 && observation.remaining.is_some_and(|n| n > 0) {
        "; reported quota not exhausted (permissions, policy or secondary limit may apply)"
    } else {
        ""
    }
}

fn provisioning_observation(observation: &HttpObservation) -> String {
    use std::fmt::Write as _;
    let mut diagnostic = format!("; response_status={}", observation.status);
    if let Some(id) = &observation.request_id {
        let _ = write!(diagnostic, "; request_id={id}");
    }
    let rates = observed_rate_fields(observation);
    if rates.iter().any(|(_, number)| number.is_some()) {
        let _ = write!(diagnostic, "; rate_resource={}", observation.resource);
    }
    for (name, value) in rates {
        if let Some(value) = value {
            let _ = write!(diagnostic, "; {name}={value}");
        }
    }
    diagnostic.push_str(quota_diagnostic(observation));
    diagnostic
}

fn trace_provisioning(
    span: &mut opentelemetry_sdk::trace::Span,
    provisioning: Option<(&'static str, &'static str)>,
    result: &Result<reqwest::Response, reqwest::Error>,
) {
    use opentelemetry::{KeyValue, trace::Span as _};
    let Some((phase, _)) = provisioning else {
        return;
    };
    span.set_attribute(KeyValue::new("briareus.provisioning.phase", phase));
    let request_id = result
        .as_ref()
        .ok()
        .and_then(|response| observed_request_id(response.headers()));
    if let Some(request_id) = request_id {
        span.set_attribute(KeyValue::new("provider.request_id", request_id));
    }
}

fn trace_http_response(span: &mut opentelemetry_sdk::trace::Span, response: &reqwest::Response) {
    use opentelemetry::{
        KeyValue,
        trace::{Span as _, Status},
    };
    let status = response.status().as_u16();
    span.set_attribute(KeyValue::new(
        "http.response.status_code",
        i64::from(status),
    ));
    if status >= 400 {
        span.set_attribute(KeyValue::new("error.type", status.to_string()));
        span.set_status(Status::error("provider HTTP error"));
    }
}

fn trace_transport_result(
    span: &mut opentelemetry_sdk::trace::Span,
    result: &Result<reqwest::Response, reqwest::Error>,
) {
    use opentelemetry::{
        KeyValue,
        trace::{Span as _, Status},
    };
    match result {
        Ok(response) => trace_http_response(span, response),
        Err(_) => {
            span.set_attribute(KeyValue::new("error.type", "transport"));
            span.set_status(Status::error("provider HTTP transport failure"));
        }
    }
}

fn checked_api_segment<'a>(segment: ApiSegment<'a>) -> Result<&'a str, HandError> {
    let value = match segment {
        ApiSegment::Literal(value) if !value.contains('/') => value,
        ApiSegment::Opaque(value) => value,
        _ => return Err(HandError::Invalid("invalid API route segment".into())),
    };
    if value.contains('\\')
        || value.chars().any(char::is_control)
        || value.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(HandError::Invalid("invalid API route segment".into()));
    }
    Ok(value)
}

fn check_no_content_status(status: u16) -> Result<(), HandError> {
    match status {
        204 => Ok(()),
        401 => Err(HandError::Unauthorized),
        403 => Err(HandError::Forbidden),
        other => Err(HandError::UpstreamStatus(other)),
    }
}

fn check_download_size_limit(max_bytes: usize) -> Result<(), HandError> {
    if !(1..=crate::download::MAX_DOWNLOAD_BYTES).contains(&max_bytes) {
        return Err(HandError::Invalid("invalid download size limit".into()));
    }
    Ok(())
}

async fn read_download_response(
    response: reqwest::Response,
    max_bytes: usize,
    resource: bool,
) -> Result<Vec<u8>, HandError> {
    use crate::download::{bounded_bytes, location, public_https, redirect};
    match response.status().as_u16() {
        200 => bounded_bytes(response, max_bytes).await,
        401 => Err(HandError::Unauthorized),
        403 => Err(HandError::Forbidden),
        status if redirect(status) => public_https(location(&response)?, max_bytes).await,
        404 if resource => Err(HandError::UpstreamStatus(404).resource_rejection()),
        status => Err(HandError::UpstreamStatus(status)),
    }
}

fn check_text_status(status: u16) -> Result<(), HandError> {
    match status {
        401 => Err(HandError::Unauthorized),
        403 => Err(HandError::Forbidden),
        400..=599 => Err(HandError::UpstreamStatus(status)),
        _ => Ok(()),
    }
}

fn sse_content_type(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|content| {
            content.split(';').next().is_some_and(|media_type| {
                media_type.trim().eq_ignore_ascii_case("text/event-stream")
            })
        })
}

fn validate_sse_response(response: &reqwest::Response) -> Result<(), HandError> {
    match response.status().as_u16() {
        200 if sse_content_type(response) => Ok(()),
        200 => Err(HandError::InvalidResponse),
        401 => Err(HandError::Unauthorized),
        403 => Err(HandError::Forbidden),
        status => Err(HandError::UpstreamStatus(status)),
    }
}

fn pagination_header(response: &reqwest::Response, key: &str) -> String {
    response
        .headers()
        .get(key)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

fn pagination_number(response: &reqwest::Response, key: &str) -> Option<i64> {
    pagination_header(response, key).trim().parse().ok()
}
/// Authenticated provider header and its fixed provider-specific request headers.
/// Credential values are used only to construct a sensitive request-local header;
/// they are never inserted into the reusable client's default header map.
pub struct ProviderRequestHeaders<'a> {
    name: &'a str,
    secret: &'a str,
    defaults: HeaderMap,
}

impl<'a> ProviderRequestHeaders<'a> {
    pub fn new(name: &'a str, secret: &'a str) -> Self {
        Self {
            name,
            secret,
            defaults: HeaderMap::new(),
        }
    }

    pub fn with_defaults(mut self, defaults: HeaderMap) -> Self {
        self.defaults = defaults;
        self
    }
}

fn authorization_header(name: &str, secret: &str) -> Result<(HeaderName, HeaderValue), HandError> {
    let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| HandError::Configuration)?;
    let mut value = HeaderValue::from_str(secret).map_err(|_| HandError::Configuration)?;
    value.set_sensitive(true);
    Ok((name, value))
}

impl JsonHttp {
    pub fn new(
        origin: &str,
        header: &str,
        secret: &str,
        verify_tls: bool,
        ca_cert_pem: Option<&str>,
    ) -> Result<Self, HandError> {
        Self::with_headers(
            origin,
            ProviderRequestHeaders::new(header, secret),
            verify_tls,
            ca_cert_pem,
        )
    }

    /// Provider-specific static headers (API version, user agent) share the same
    /// TLS, deadlines, response limit and redirect policy as ordinary clients.
    pub fn with_headers(
        origin: &str,
        headers: ProviderRequestHeaders<'_>,
        verify_tls: bool,
        ca_cert_pem: Option<&str>,
    ) -> Result<Self, HandError> {
        let auth = authorization_header(headers.name, headers.secret)?;
        Self::build(
            origin,
            Some(auth),
            verify_tls,
            ca_cert_pem,
            headers.defaults,
        )
    }

    /// Explicit anonymous, read-only client. No credential header is attached.
    pub fn anonymous(
        origin: &str,
        verify_tls: bool,
        ca_cert_pem: Option<&str>,
        headers: HeaderMap,
    ) -> Result<Self, HandError> {
        Self::build(origin, None, verify_tls, ca_cert_pem, headers)
    }

    fn build(
        origin: &str,
        auth: Option<(HeaderName, HeaderValue)>,
        verify_tls: bool,
        ca_cert_pem: Option<&str>,
        headers: HeaderMap,
    ) -> Result<Self, HandError> {
        let origin = provider_origin(origin)?;
        let client = provider_client(verify_tls, ca_cert_pem, headers)?;
        Ok(Self {
            client,
            origin,
            auth,
            observer: None,
            provider_scope: None,
            provisioning: None,
        })
    }

    /// Associate only provider-owned HTTP clients with provider telemetry.
    /// Control Panel, audit and policy requests keep their own boundaries.
    pub fn with_provider_scope(mut self, scope: &'static str) -> Self {
        self.provider_scope = Some(scope);
        self
    }
    /// Scope diagnostics to one provider provisioning operation, without
    /// mutating the cached client or changing ordinary REST error contracts.
    pub fn with_provisioning_context(&self, phase: &'static str, hint: &'static str) -> Self {
        let mut http = self.clone();
        http.provisioning = Some((phase, hint));
        http
    }

    fn provisioning_error(
        &self,
        error: HandError,
        observation: Option<&HttpObservation>,
        category: Option<&'static str>,
    ) -> HandError {
        let Some((phase, hint)) = self.provisioning else {
            return error;
        };
        let mut diagnostics = observation
            .map(provisioning_observation)
            .unwrap_or_default();
        if let Some(category) = category {
            diagnostics.push_str("; provider_category=");
            diagnostics.push_str(category);
        }
        error.with_provisioning_observation(phase, hint, diagnostics)
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response, HandError> {
        use opentelemetry::trace::Span as _;
        let request = request.build().map_err(|_| HandError::Transport)?;
        let mut span = self
            .provider_scope
            .and_then(|scope| crate::telemetry::provider_span(scope, request.method().as_str()));
        let result = self.client.execute(request).await;
        if let Some(span) = span.as_mut() {
            trace_provisioning(span, self.provisioning, &result);
            trace_transport_result(span, &result);
            span.end();
        }
        let response = result.map_err(|_| HandError::Transport)?;
        self.observe(&response);
        Ok(response)
    }

    /// Rebind request-local authorization while retaining the validated
    /// client's connection pool. Auth never resides in the pool's default headers.
    pub fn with_auth(mut self, header: &str, secret: &str) -> Result<Self, HandError> {
        self.auth = Some(authorization_header(header, secret)?);
        Ok(self)
    }

    pub fn with_observer(mut self, observer: Observer) -> Self {
        self.observer = Some(observer);
        self
    }
    fn observe(&self, response: &reqwest::Response) {
        if let Some(observer) = &self.observer {
            observer(Self::observation(response));
        }
    }

    fn observation(response: &reqwest::Response) -> HttpObservation {
        let headers = response.headers();
        HttpObservation {
            status: response.status().as_u16(),
            resource: observation_header(headers, "x-ratelimit-resource")
                .filter(|value| safe_observation_field(value))
                .unwrap_or("core")
                .into(),
            limit: observed_number(headers, "x-ratelimit-limit", "ratelimit-limit"),
            remaining: observed_number(headers, "x-ratelimit-remaining", "ratelimit-remaining"),
            used: observed_number(headers, "x-ratelimit-used", "ratelimit-used"),
            reset_epoch: observed_number(headers, "x-ratelimit-reset", "ratelimit-reset"),
            retry_after: observed_nonnegative(headers, "retry-after"),
            request_id: observed_request_id(headers),
        }
    }

    fn target(&self, segments: &[&str], query: &[(&str, &str)]) -> Result<Url, HandError> {
        let segments: Vec<_> = segments
            .iter()
            .map(|value| ApiSegment::Literal(value))
            .collect();
        self.typed_target(&segments, query)
    }

    fn typed_target(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
    ) -> Result<Url, HandError> {
        let mut url = self.origin.clone();
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| HandError::Configuration)?;
            path.pop_if_empty();
            for segment in segments {
                path.push(checked_api_segment(*segment)?);
            }
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    fn json_request_headers(&self, method: &Method) -> Result<HeaderMap, HandError> {
        let mut headers = HeaderMap::new();
        if let Some((name, value)) = &self.auth {
            headers.insert(name.clone(), value.clone());
        } else if !matches!(*method, Method::GET | Method::HEAD) {
            return Err(HandError::Forbidden);
        }
        headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        Ok(headers)
    }

    /// Send a JSON command to a private service that returns HTTP 204.
    /// No redirect or raw upstream error body is exposed to the caller.
    pub async fn post_no_content(
        &self,
        segments: &[&str],
        payload: &Value,
    ) -> Result<(), HandError> {
        let url = self.target(segments, &[])?;
        let headers = self.json_request_headers(&Method::POST)?;
        let request = self.client.post(url).headers(headers).json(payload);
        let response = self.send(request).await?;
        check_no_content_status(response.status().as_u16())
    }

    /// Raw read pinned to the provider API route. A provider-issued redirect
    /// leaves the authenticated client and is handled by the shared public
    /// HTTPS downloader with fresh DNS validation and no provider credentials.
    pub async fn read_bytes(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<Vec<u8>, HandError> {
        self.read_bytes_impl(segments, query, max_bytes, false)
            .await
    }

    /// A caller-selected provider resource may be missing at the authenticated
    /// API endpoint. Redirect-target errors are not classified as rejections.
    pub async fn read_resource_bytes(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<Vec<u8>, HandError> {
        self.read_bytes_impl(segments, query, max_bytes, true).await
    }

    fn authenticated_get(&self, url: Url) -> reqwest::RequestBuilder {
        let mut request = self.client.get(url);
        if let Some((name, value)) = &self.auth {
            request = request.header(name, value.clone());
        }
        request
    }

    async fn read_bytes_impl(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        max_bytes: usize,
        resource: bool,
    ) -> Result<Vec<u8>, HandError> {
        check_download_size_limit(max_bytes)?;
        let url = self.typed_target(segments, query)?;
        let response = self.send(self.authenticated_get(url)).await?;
        read_download_response(response, max_bytes, resource).await
    }

    /// Text response at the selected provider origin; never follow redirects
    /// or silently switch identity for logs.
    pub async fn read_text(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<String, HandError> {
        let url = self.typed_target(segments, query)?;
        let response = self.send(self.authenticated_get(url)).await?;
        check_text_status(response.status().as_u16())?;
        let bytes = crate::download::bounded_bytes(response, max_bytes).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    pub async fn json(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        payload: Option<&Value>,
    ) -> Result<Value, HandError> {
        let segments: Vec<_> = segments
            .iter()
            .map(|value| ApiSegment::Literal(value))
            .collect();
        Ok(self
            .json_response(method, &segments, query, payload)
            .await?
            .body)
    }

    fn sse_post_request(
        &self,
        segments: &[&str],
        payload: &Value,
        deadline: Duration,
    ) -> Result<reqwest::RequestBuilder, HandError> {
        if deadline.is_zero() || deadline > Duration::from_secs(300) {
            return Err(HandError::Invalid("invalid SSE deadline".into()));
        }
        let (name, value) = self.auth.as_ref().ok_or(HandError::Forbidden)?;
        let url = self.target(segments, &[])?;
        Ok(self
            .client
            .post(url)
            .header(name, value.clone())
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .timeout(deadline)
            .json(payload))
    }

    /// Authenticated, bounded SSE POST. The visitor determines the terminal event.
    /// Dropping the caller cancels reading, not the remote provider operation.
    pub async fn post_sse<F>(
        &self,
        segments: &[&str],
        payload: &Value,
        deadline: Duration,
        mut visitor: F,
    ) -> Result<(), HandError>
    where
        F: FnMut(&str) -> Result<bool, HandError> + Send,
    {
        let request = self.sse_post_request(segments, payload, deadline)?;
        let response = self.send(request).await?;
        validate_sse_response(&response)?;
        read_sse_stream(response, &mut visitor).await
    }

    /// Same bounded transport, with exact success status and opaque selectors.
    pub async fn json_response(
        &self,
        method: Method,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        payload: Option<&Value>,
    ) -> Result<JsonResponse, HandError> {
        let url = self.typed_target(segments, query)?;
        self.json_at(method, url, payload).await
    }

    /// Provider APIs with mandatory trailing slash (e.g. Django REST).
    /// The empty final path segment is appended by the transport, never a caller.
    pub async fn json_trailing(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        payload: Option<&Value>,
    ) -> Result<Value, HandError> {
        let mut url = self.target(segments, query)?;
        url.path_segments_mut()
            .map_err(|_| HandError::Configuration)?
            .push("");
        Ok(self.json_at(method, url, payload).await?.body)
    }
    fn json_request(
        &self,
        method: Method,
        url: Url,
        payload: Option<&Value>,
    ) -> Result<reqwest::RequestBuilder, HandError> {
        let headers = self.json_request_headers(&method)?;
        let mut request = self.client.request(method, url).headers(headers);
        if let Some(payload) = payload {
            request = request.json(payload);
        }
        Ok(request)
    }

    async fn rejected_json_response(
        &self,
        response: reqwest::Response,
        observed: Option<&HttpObservation>,
    ) -> HandError {
        let error = match response.status().as_u16() {
            401 => HandError::Unauthorized,
            403 => HandError::Forbidden,
            status => HandError::UpstreamStatus(status),
        };
        let category = if self.provisioning.is_some()
            && response.content_length().is_some_and(|n| n <= 16 * 1024)
        {
            crate::download::bounded_bytes(response, 16 * 1024)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|body| provisioning_category(&body))
        } else {
            None
        };
        self.provisioning_error(error, observed, category)
    }

    fn decoded_json_body(
        &self,
        bytes: &[u8],
        observed: Option<&HttpObservation>,
    ) -> Result<Value, HandError> {
        if bytes.is_empty() {
            return Ok(serde_json::json!({}));
        }
        serde_json::from_slice(bytes)
            .map_err(|_| self.provisioning_error(HandError::InvalidResponse, observed, None))
    }

    async fn successful_json_response(
        &self,
        response: reqwest::Response,
        observed: Option<&HttpObservation>,
    ) -> Result<JsonResponse, HandError> {
        let status = response.status().as_u16();
        let next_page = pagination_header(&response, "x-next-page");
        let total = pagination_number(&response, "x-total");
        let total_pages = pagination_number(&response, "x-total-pages");
        let bytes = crate::download::bounded_bytes(response, MAX_RESPONSE_BYTES)
            .await
            .map_err(|error| self.provisioning_error(error, observed, None))?;
        Ok(JsonResponse {
            status,
            body: self.decoded_json_body(&bytes, observed)?,
            next_page,
            total,
            total_pages,
        })
    }

    async fn json_at(
        &self,
        method: Method,
        url: Url,
        payload: Option<&Value>,
    ) -> Result<JsonResponse, HandError> {
        let request = self.json_request(method, url, payload)?;
        let response = self
            .send(request)
            .await
            .map_err(|error| self.provisioning_error(error, None, None))?;
        let observed = self.provisioning.map(|_| Self::observation(&response));
        if !response.status().is_success() {
            return Err(self
                .rejected_json_response(response, observed.as_ref())
                .await);
        }
        self.successful_json_response(response, observed.as_ref())
            .await
    }
}

/// A bounded, incremental SSE decoder. Chunk boundaries never define events.
#[derive(Default)]
struct SseDecoder {
    total_bytes: usize,
    line: Vec<u8>,
    event: String,
}

impl SseDecoder {
    fn consume_chunk<F>(&mut self, chunk: &[u8], visitor: &mut F) -> Result<bool, HandError>
    where
        F: FnMut(&str) -> Result<bool, HandError>,
    {
        self.total_bytes = self
            .total_bytes
            .checked_add(chunk.len())
            .ok_or(HandError::InvalidResponse)?;
        if self.total_bytes > MAX_RESPONSE_BYTES {
            return Err(HandError::InvalidResponse);
        }
        for &byte in chunk {
            if byte == b'\n' {
                if self.complete_line(visitor)? {
                    return Ok(true);
                }
            } else {
                self.line.push(byte);
            }
        }
        Ok(false)
    }

    fn complete_line<F>(&mut self, visitor: &mut F) -> Result<bool, HandError>
    where
        F: FnMut(&str) -> Result<bool, HandError>,
    {
        let text = std::str::from_utf8(&self.line)
            .map_err(|_| HandError::InvalidResponse)?
            .trim_end_matches('\r');
        let terminal = if text.is_empty() {
            let finished = !self.event.is_empty() && visitor(&self.event)?;
            self.event.clear();
            finished
        } else {
            if let Some(data) = text.strip_prefix("data:") {
                if !self.event.is_empty() {
                    self.event.push('\n');
                }
                self.event.push_str(data.strip_prefix(' ').unwrap_or(data));
            }
            false
        };
        self.line.clear();
        Ok(terminal)
    }
}

async fn read_sse_stream<F>(
    mut response: reqwest::Response,
    visitor: &mut F,
) -> Result<(), HandError>
where
    F: FnMut(&str) -> Result<bool, HandError> + Send,
{
    let mut decoder = SseDecoder::default();
    while let Some(chunk) = response.chunk().await.map_err(|_| HandError::Transport)? {
        if decoder.consume_chunk(&chunk, visitor)? {
            return Ok(());
        }
    }
    Err(HandError::InvalidResponse)
}

// Only fixed categories are exported. A provider assertion is not
// independent evidence of the ultimate authorization or rate-limit cause.
fn provisioning_category(body: &Value) -> Option<&'static str> {
    let message = body.get("message")?.as_str()?.to_ascii_lowercase();
    if message == "resource not accessible by integration" {
        Some("integration_access_denied")
    } else if message.contains("secondary rate limit") {
        Some("reported_secondary_rate_limit")
    } else if message.contains("rate limit exceeded") {
        Some("reported_rate_limit")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ApiSegment, HandError, HttpObservation, JsonHttp, MAX_RESPONSE_BYTES,
        ProviderRequestHeaders, SseDecoder, observed_request_id, provisioning_observation,
    };

    fn http_fixture(origin: &str) -> JsonHttp {
        JsonHttp::new(origin, "PRIVATE-TOKEN", "fixture", true, None).unwrap()
    }

    async fn read_request_headers<R>(reader: &mut R) -> String
    where
        R: tokio::io::AsyncBufRead + Unpin,
    {
        use tokio::io::AsyncBufReadExt;
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap() == 0 {
                break;
            }
            let complete = line == "\r\n";
            headers.push_str(&line);
            if complete {
                break;
            }
        }
        headers.to_ascii_lowercase()
    }

    async fn capture_request_headers(listener: tokio::net::TcpListener) -> String {
        use tokio::io::{AsyncWriteExt, BufReader};
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let headers = read_request_headers(&mut reader).await;
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        headers
    }

    fn provider_http_with_user_agent(origin: &str) -> JsonHttp {
        use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};
        let mut defaults = HeaderMap::new();
        defaults.insert(USER_AGENT, HeaderValue::from_static("briareus-test"));
        let headers =
            ProviderRequestHeaders::new("Authorization", "secret").with_defaults(defaults);
        JsonHttp::with_headers(origin, headers, true, None).unwrap()
    }

    #[tokio::test]
    async fn provider_headers_keep_authorization_request_local_and_sensitive() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(capture_request_headers(listener));
        let http = provider_http_with_user_agent(&origin);
        assert!(
            http.client
                .get(&origin)
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
        let request = server.await.unwrap();
        assert!(request.contains("user-agent: briareus-test"));
        assert!(!request.contains("authorization:"));
        assert!(http.auth.as_ref().unwrap().1.is_sensitive());
    }

    #[test]
    fn provider_headers_reject_invalid_auth_name_and_value() {
        for name in ["bad name", "bad\nname"] {
            let headers = ProviderRequestHeaders::new(name, "secret");
            assert!(JsonHttp::with_headers("https://example.test", headers, true, None).is_err());
        }
        let headers = ProviderRequestHeaders::new("Authorization", "secret\nline");
        assert!(JsonHttp::with_headers("https://example.test", headers, true, None).is_err());
    }

    #[test]
    fn path_prefix_and_untrusted_route_segments_are_checked() {
        let http = http_fixture("http://127.0.0.1:5050/base");
        assert_eq!(
            http.target(&["api", "v5", "query_range"], &[])
                .unwrap()
                .path(),
            "/base/api/v5/query_range"
        );
        assert!(http.target(&["api", "../internal"], &[]).is_err());
        assert!(http.target(&["api", "foo/bar"], &[]).is_err());
    }

    #[test]
    fn opaque_selector_rejects_absolute_or_parent_escape() {
        let http = http_fixture("https://example.test/api/v4");
        for bad in [
            "../other",
            "team/../other",
            "/other",
            "team//other",
            "team/./other",
        ] {
            assert!(http.typed_target(&[ApiSegment::Opaque(bad)], &[]).is_err());
        }
    }

    #[test]
    fn sse_accepts_fragmented_terminal_events() {
        let mut decoder = SseDecoder::default();
        let mut events = Vec::new();
        let mut visitor = |event: &str| {
            events.push(event.to_owned());
            Ok(event == "second")
        };
        assert!(!decoder.consume_chunk(b"data: fir", &mut visitor).unwrap());
        assert!(!decoder.consume_chunk(b"st\n\n", &mut visitor).unwrap());
        assert!(
            decoder
                .consume_chunk(b"data: second\r\n\r\n", &mut visitor)
                .unwrap()
        );
        assert_eq!(events, vec!["first", "second"]);
    }

    #[test]
    fn sse_preserves_multiline_payloads_and_ignores_metadata() {
        let mut decoder = SseDecoder::default();
        let mut observed = String::new();
        let mut visitor = |event: &str| {
            observed = event.to_owned();
            Ok(true)
        };
        let chunk = b"id: 4\nevent: notice\ndata: alpha\ndata: beta\n\n";
        assert!(decoder.consume_chunk(chunk, &mut visitor).unwrap());
        assert_eq!(observed, "alpha\nbeta");
    }

    #[test]
    fn provisioning_diagnostics_use_only_verified_rate_fields() {
        let observation = HttpObservation {
            status: 403,
            resource: "core".into(),
            limit: None,
            remaining: Some(0),
            used: None,
            reset_epoch: None,
            retry_after: None,
            request_id: Some("safe-id".into()),
        };
        assert_eq!(
            provisioning_observation(&observation),
            "; response_status=403; request_id=safe-id; rate_resource=core; remaining=0; reported quota exhausted"
        );
    }

    #[test]
    fn untrusted_request_id_does_not_fall_back_to_other_headers() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-github-request-id", "unsafe with spaces".parse().unwrap());
        headers.insert("x-request-id", "safe-id".parse().unwrap());
        assert_eq!(observed_request_id(&headers), None);
        headers.remove("x-github-request-id");
        assert_eq!(observed_request_id(&headers).as_deref(), Some("safe-id"));
    }

    #[test]
    fn sse_rejects_invalid_utf8_and_oversized_streams() {
        let mut decoder = SseDecoder::default();
        let mut visitor = |_: &str| Ok(false);
        assert!(matches!(
            decoder.consume_chunk(b"data: \xff\n\n", &mut visitor),
            Err(HandError::InvalidResponse)
        ));
        let mut decoder = SseDecoder::default();
        assert!(matches!(
            decoder.consume_chunk(&vec![b'x'; MAX_RESPONSE_BYTES + 1], &mut visitor),
            Err(HandError::InvalidResponse)
        ));
    }

    #[test]
    fn rejects_credentials_in_origin_and_paths_that_escape_api() {
        for origin in [
            "https://user:password@example.test",
            "file:///tmp/test",
            "https://example.test/?bearer=sensitive",
        ] {
            assert!(JsonHttp::new(origin, "SIGNOZ-API-KEY", "fake", true, None).is_err());
        }
    }
    #[test]
    fn opaque_project_selector_stays_one_percent_encoded_segment() {
        let http = http_fixture("https://example.test/api/v4");
        let target = http
            .typed_target(
                &[
                    ApiSegment::Literal("projects"),
                    ApiSegment::Opaque("team/sub/project"),
                    ApiSegment::Literal("fork"),
                ],
                &[],
            )
            .unwrap();
        assert_eq!(
            target.as_str(),
            "https://example.test/api/v4/projects/team%2Fsub%2Fproject/fork"
        );
    }
}
