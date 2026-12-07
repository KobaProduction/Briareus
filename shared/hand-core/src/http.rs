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
            header,
            secret,
            verify_tls,
            ca_cert_pem,
            HeaderMap::new(),
        )
    }

    /// Provider-specific static headers (API version, user agent) share the same
    /// TLS, deadlines, response limit and redirect policy as ordinary clients.
    pub fn with_headers(
        origin: &str,
        header: &str,
        secret: &str,
        verify_tls: bool,
        ca_cert_pem: Option<&str>,
        headers: HeaderMap,
    ) -> Result<Self, HandError> {
        let name =
            HeaderName::from_bytes(header.as_bytes()).map_err(|_| HandError::Configuration)?;
        let mut value = HeaderValue::from_str(secret).map_err(|_| HandError::Configuration)?;
        value.set_sensitive(true);
        Self::build(
            origin,
            Some((name, value)),
            verify_tls,
            ca_cert_pem,
            headers,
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
        let origin = Url::parse(origin).map_err(|_| HandError::Configuration)?;
        if !matches!(origin.scheme(), "http" | "https")
            || origin.host_str().is_none()
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return Err(HandError::Configuration);
        }
        let mut builder = Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(8))
            .pool_max_idle_per_host(4)
            .default_headers(headers)
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .danger_accept_invalid_certs(!verify_tls);
        if let Some(pem) = ca_cert_pem.filter(|pem| !pem.is_empty()) {
            let pem = pem.replace("\\n", "\n");
            let cert = reqwest::Certificate::from_pem(pem.as_bytes())
                .map_err(|_| HandError::Configuration)?;
            builder = builder.add_root_certificate(cert);
        }
        Ok(Self {
            client: builder.build().map_err(|_| HandError::Configuration)?,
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
        let mut diagnostics = String::new();
        if let Some(obs) = observation {
            use std::fmt::Write as _;
            let _ = write!(diagnostics, "; response_status={}", obs.status);
            if let Some(id) = &obs.request_id {
                let _ = write!(diagnostics, "; request_id={id}");
            }
            if [
                obs.limit,
                obs.remaining,
                obs.used,
                obs.reset_epoch,
                obs.retry_after,
            ]
            .into_iter()
            .any(|v| v.is_some())
            {
                let _ = write!(diagnostics, "; rate_resource={}", obs.resource);
            }
            for (name, value) in [
                ("limit", obs.limit),
                ("remaining", obs.remaining),
                ("used", obs.used),
                ("reset_epoch", obs.reset_epoch),
                ("retry_after_seconds", obs.retry_after),
            ] {
                if let Some(value) = value {
                    let _ = write!(diagnostics, "; {name}={value}");
                }
            }
            if matches!(obs.status, 403 | 429) && obs.remaining == Some(0) {
                diagnostics.push_str("; reported quota exhausted");
            } else if obs.status == 403 && obs.remaining.is_some_and(|n| n > 0) {
                diagnostics.push_str("; reported quota not exhausted (permissions, policy or secondary limit may apply)");
            }
        }
        if let Some(category) = category {
            diagnostics.push_str("; provider_category=");
            diagnostics.push_str(category);
        }
        error.with_provisioning_observation(phase, hint, diagnostics)
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response, HandError> {
        use opentelemetry::{
            KeyValue,
            trace::{Span, Status},
        };
        let request = request.build().map_err(|_| HandError::Transport)?;
        let mut span = self
            .provider_scope
            .and_then(|scope| crate::telemetry::provider_span(scope, request.method().as_str()));
        let result = self.client.execute(request).await;
        if let Some(span) = span.as_mut() {
            if let Some((phase, _)) = self.provisioning {
                span.set_attribute(KeyValue::new("briareus.provisioning.phase", phase));
                if let Some(id) = result
                    .as_ref()
                    .ok()
                    .and_then(|response| Self::observation(response).request_id)
                {
                    span.set_attribute(KeyValue::new("provider.request_id", id));
                }
            }
            match &result {
                Ok(response) => {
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
                Err(_) => {
                    span.set_attribute(KeyValue::new("error.type", "transport"));
                    span.set_status(Status::error("provider HTTP transport failure"));
                }
            }
            span.end();
        }
        let response = result.map_err(|_| HandError::Transport)?;
        self.observe(&response);
        Ok(response)
    }

    /// Rebind request-local authorization while retaining the validated
    /// client's connection pool. Auth never resides in the pool's default headers.
    pub fn with_auth(mut self, header: &str, secret: &str) -> Result<Self, HandError> {
        let name =
            HeaderName::from_bytes(header.as_bytes()).map_err(|_| HandError::Configuration)?;
        let mut value = HeaderValue::from_str(secret).map_err(|_| HandError::Configuration)?;
        value.set_sensitive(true);
        self.auth = Some((name, value));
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
        let text = |key: &str| headers.get(key).and_then(|v| v.to_str().ok());
        let safe = |s: &str| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b":-_".contains(&b))
        };
        let number = |key: &str| {
            text(key)
                .and_then(|v| v.trim().parse::<i64>().ok())
                .filter(|v| *v >= 0)
        };
        HttpObservation {
            status: response.status().as_u16(),
            resource: text("x-ratelimit-resource")
                .filter(|s| safe(s))
                .unwrap_or("core")
                .into(),
            limit: number("x-ratelimit-limit").or_else(|| number("ratelimit-limit")),
            remaining: number("x-ratelimit-remaining").or_else(|| number("ratelimit-remaining")),
            used: number("x-ratelimit-used").or_else(|| number("ratelimit-used")),
            reset_epoch: number("x-ratelimit-reset").or_else(|| number("ratelimit-reset")),
            retry_after: number("retry-after"),
            request_id: text("x-github-request-id")
                .or_else(|| text("x-request-id"))
                .filter(|s| safe(s))
                .map(str::to_owned),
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
                let value = match segment {
                    ApiSegment::Literal(value) if !value.contains('/') => *value,
                    ApiSegment::Opaque(value) => *value,
                    _ => return Err(HandError::Invalid("invalid API route segment".into())),
                };
                if value.contains('\\')
                    || value.chars().any(char::is_control)
                    || value.split('/').any(|part| matches!(part, "" | "." | ".."))
                {
                    return Err(HandError::Invalid("invalid API route segment".into()));
                }
                path.push(value);
            }
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    /// Send a JSON command to a private service that returns HTTP 204.
    ///
    /// Unlike `json`, this does not deserialize a response body. No redirects
    /// or raw upstream error bodies are exposed to the caller.
    pub async fn post_no_content(
        &self,
        segments: &[&str],
        payload: &Value,
    ) -> Result<(), HandError> {
        let url = self.target(segments, &[])?;
        let mut headers = HeaderMap::new();
        let (name, value) = self.auth.as_ref().ok_or(HandError::Forbidden)?;
        headers.insert(name.clone(), value.clone());
        headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        let response = self
            .send(self.client.post(url).headers(headers).json(payload))
            .await?;
        let status = response.status();
        if status.as_u16() == 401 {
            return Err(HandError::Unauthorized);
        }
        if status.as_u16() == 403 {
            return Err(HandError::Forbidden);
        }
        if status != reqwest::StatusCode::NO_CONTENT {
            return Err(HandError::UpstreamStatus(status.as_u16()));
        }
        Ok(())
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

    async fn read_bytes_impl(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        max_bytes: usize,
        resource: bool,
    ) -> Result<Vec<u8>, HandError> {
        use crate::download::{
            MAX_DOWNLOAD_BYTES, bounded_bytes, location, public_https, redirect,
        };
        if !(1..=MAX_DOWNLOAD_BYTES).contains(&max_bytes) {
            return Err(HandError::Invalid("invalid download size limit".into()));
        }
        let url = self.typed_target(segments, query)?;
        let mut request = self.client.get(url);
        if let Some((name, value)) = &self.auth {
            request = request.header(name, value.clone());
        }
        let response = self.send(request).await?;
        let status = response.status().as_u16();
        match status {
            200 => bounded_bytes(response, max_bytes).await,
            401 => Err(HandError::Unauthorized),
            403 => Err(HandError::Forbidden),
            status if redirect(status) => public_https(location(&response)?, max_bytes).await,
            404 if resource => Err(HandError::UpstreamStatus(404).resource_rejection()),
            status => Err(HandError::UpstreamStatus(status)),
        }
    }

    /// Text response at the selected provider origin; do not follow redirects
    /// or silently switch identity for logs.
    pub async fn read_text(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        max_bytes: usize,
    ) -> Result<String, HandError> {
        let mut request = self.client.get(self.typed_target(segments, query)?);
        if let Some((name, value)) = &self.auth {
            request = request.header(name, value.clone());
        }
        let response = self.send(request).await?;
        let status = response.status().as_u16();
        match status {
            401 => return Err(HandError::Unauthorized),
            403 => return Err(HandError::Forbidden),
            400..=599 => return Err(HandError::UpstreamStatus(status)),
            _ => {}
        }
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

    /// Authenticated SSE POST on a fixed provider route. The visitor returns true
    /// on a terminal event. No retry, redirect, unbounded buffering or raw error
    /// body exposure. A dropped caller cancels reading, not the remote task.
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
        if deadline.is_zero() || deadline > Duration::from_secs(300) {
            return Err(HandError::Invalid("invalid SSE deadline".into()));
        }
        let (name, value) = self.auth.as_ref().ok_or(HandError::Forbidden)?;
        let url = self.target(segments, &[])?;
        let mut response = self
            .send(
                self.client
                    .post(url)
                    .header(name, value.clone())
                    .header(reqwest::header::ACCEPT, "text/event-stream")
                    .timeout(deadline)
                    .json(payload),
            )
            .await?;
        match response.status().as_u16() {
            200 => {}
            401 => return Err(HandError::Unauthorized),
            403 => return Err(HandError::Forbidden),
            status => return Err(HandError::UpstreamStatus(status)),
        }
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream"))
            })
        {
            return Err(HandError::InvalidResponse);
        }
        let mut total = 0usize;
        let mut line = Vec::new();
        let mut event = String::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| HandError::Transport)? {
            total = total
                .checked_add(chunk.len())
                .ok_or(HandError::InvalidResponse)?;
            if total > MAX_RESPONSE_BYTES {
                return Err(HandError::InvalidResponse);
            }
            for b in chunk {
                if b != b'\n' {
                    line.push(b);
                    continue;
                }
                let text = std::str::from_utf8(&line)
                    .map_err(|_| HandError::InvalidResponse)?
                    .trim_end_matches('\r');
                if text.is_empty() {
                    if !event.is_empty() && visitor(&event)? {
                        return Ok(());
                    }
                    event.clear();
                } else if let Some(data) = text.strip_prefix("data:") {
                    if !event.is_empty() {
                        event.push('\n');
                    }
                    event.push_str(data.strip_prefix(' ').unwrap_or(data));
                }
                line.clear();
            }
        }
        Err(HandError::InvalidResponse)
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
    async fn json_at(
        &self,
        method: Method,
        url: Url,
        payload: Option<&Value>,
    ) -> Result<JsonResponse, HandError> {
        let mut headers = HeaderMap::new();
        if let Some((name, value)) = &self.auth {
            headers.insert(name.clone(), value.clone());
        } else if !matches!(method, Method::GET | Method::HEAD) {
            return Err(HandError::Forbidden);
        }
        headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static("application/json"),
        );
        let mut request = self.client.request(method, url).headers(headers);
        if let Some(payload) = payload {
            request = request.json(payload);
        }
        let response = self
            .send(request)
            .await
            .map_err(|e| self.provisioning_error(e, None, None))?;
        let status = response.status();
        let observation = self.provisioning.map(|_| Self::observation(&response));
        if !status.is_success() {
            let error = match status.as_u16() {
                401 => HandError::Unauthorized,
                403 => HandError::Forbidden,
                status => HandError::UpstreamStatus(status),
            };
            // Only classify a small, bounded provider JSON body. No message,
            // URL, token or arbitrary provider field is copied into the error.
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
            return Err(self.provisioning_error(error, observation.as_ref(), category));
        }
        let pagination = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        let next_page = pagination("x-next-page");
        let total = pagination("x-total").trim().parse().ok();
        let total_pages = pagination("x-total-pages").trim().parse().ok();
        let bytes = crate::download::bounded_bytes(response, MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| self.provisioning_error(e, observation.as_ref(), None))?;
        let body = if bytes.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_slice(&bytes).map_err(|_| {
                self.provisioning_error(HandError::InvalidResponse, observation.as_ref(), None)
            })?
        };
        Ok(JsonResponse {
            status: status.as_u16(),
            body,
            next_page,
            total,
            total_pages,
        })
    }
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
    use super::{ApiSegment, JsonHttp};

    #[test]
    fn rejects_credentials_in_origin_and_paths_that_escape_api() {
        for origin in [
            "https://user:password@example.test",
            "file:///tmp/test",
            "https://example.test/?bearer=sensitive",
        ] {
            assert!(JsonHttp::new(origin, "SIGNOZ-API-KEY", "fake", true, None).is_err());
        }
        let http = JsonHttp::new(
            "http://127.0.0.1:5050/base",
            "SIGNOZ-API-KEY",
            "fake",
            true,
            None,
        )
        .unwrap();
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
    fn opaque_project_selector_stays_one_percent_encoded_segment() {
        let http = JsonHttp::new(
            "https://example.test/api/v4",
            "PRIVATE-TOKEN",
            "fixture",
            true,
            None,
        )
        .unwrap();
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
}
