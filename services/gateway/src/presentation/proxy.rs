//! Cookie-stateless bounded-connection HTTP reverse proxy for Control Panel UI/API.
//! MCP forwarding and WebSocket relay intentionally belong to separate authority paths.
use std::time::Duration;

use super::browser_sessions::is_gateway_cookie;
use crate::{application::browser_session::SessionLease, infrastructure::telemetry::ProxyFailure};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode, Uri, header, request::Parts},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use reqwest::{Client, redirect::Policy};
use url::Url;

#[derive(Clone)]
pub struct Proxy {
    client: Client,
    origin: Url,
    name: &'static str,
}

#[derive(Clone, Copy)]
pub enum ProxyKind {
    Api,
    Ui,
}

const FILTER_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

fn allowed_header(name: &HeaderName) -> bool {
    !FILTER_HEADERS.contains(&name.as_str())
}

// Real W3C device verification can include startup, UI acquisition and
// confirmed cleanup. Extend only its authenticated, fixed administration
// route: normal Panel/API traffic retains the 30-second ceiling.
fn upstream_header_timeout(kind: ProxyKind, method: &axum::http::Method, path: &str) -> Duration {
    if matches!(kind, ProxyKind::Api)
        && *method == axum::http::Method::POST
        && path == "/api/appium/profiles/verify"
    {
        Duration::from_secs(300)
    } else {
        Duration::from_secs(30)
    }
}

fn forward_request_header(name: &HeaderName) -> bool {
    allowed_header(name)
        && name != header::HOST
        && name != header::CONTENT_LENGTH
        && name.as_str() != "x-forwarded-host"
        && name.as_str() != "x-forwarded-proto"
}

fn preserve_public_host(incoming: &HeaderMap, outgoing: &mut HeaderMap) {
    if let Some(host) = incoming.get(header::HOST) {
        outgoing.insert("x-forwarded-host", host.clone());
        outgoing.insert(header::HOST, host.clone());
    }
}

fn preserve_public_proto(incoming: &HeaderMap, outgoing: &mut HeaderMap) {
    let proto = incoming
        .get("x-forwarded-proto")
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("http"));
    outgoing.insert("x-forwarded-proto", proto);
}

fn transport_failure(error: &reqwest::Error) -> ProxyFailure {
    if error.is_timeout() {
        return ProxyFailure::Timeout;
    }
    if error.is_connect() {
        return ProxyFailure::Connect;
    }
    ProxyFailure::Transport
}

fn request_lease(parts: &Parts) -> Result<Option<SessionLease>, Box<Response>> {
    let lease = parts.extensions.get::<SessionLease>().cloned();
    if session_is_active(lease.as_ref()) {
        return Ok(lease);
    }
    Err(Box::new(StatusCode::UNAUTHORIZED.into_response()))
}

fn session_is_active(lease: Option<&SessionLease>) -> bool {
    lease.is_none_or(SessionLease::is_active)
}

fn forward_response_header(name: &HeaderName, value: &HeaderValue, session_bound: bool) -> bool {
    if !allowed_header(name)
        || name == header::CONTENT_LENGTH
        || name.as_str() == "x-briareus-session-changed"
        || (session_bound && name == header::CACHE_CONTROL)
    {
        return false;
    }
    !gateway_cookie_header(name, value)
}

fn gateway_cookie_header(name: &HeaderName, value: &HeaderValue) -> bool {
    name == header::SET_COOKIE
        && value
            .to_str()
            .ok()
            .and_then(|value| value.split_once('='))
            .is_some_and(|(key, _)| is_gateway_cookie(key.trim()))
}

fn response_body(upstream: reqwest::Response, lease: Option<SessionLease>) -> Body {
    match lease {
        Some(lease) => leased_response_body(upstream, lease),
        None => Body::from_stream(upstream.bytes_stream()),
    }
}

fn leased_response_body(upstream: reqwest::Response, lease: SessionLease) -> Body {
    let stream = stream::unfold(
        (Box::pin(upstream.bytes_stream()), lease),
        |(mut upstream, lease)| async move {
            let chunk = tokio::select! {
                biased;
                _ = lease.wait_inactive() => return None,
                chunk = upstream.next() => chunk,
            };
            if !lease.is_active() {
                return None;
            }
            chunk.map(|chunk| (chunk, (upstream, lease)))
        },
    );
    Body::from_stream(stream)
}

fn build_response(
    builder: axum::http::response::Builder,
    body: Body,
    status: StatusCode,
) -> Response {
    match builder.body(body) {
        Ok(mut response) => {
            if status.is_server_error() {
                response.extensions_mut().insert(ProxyFailure::UpstreamHttp);
            }
            response
        }
        Err(_) => response_build_failure(),
    }
}

fn response_build_failure() -> Response {
    let mut response = StatusCode::BAD_GATEWAY.into_response();
    response
        .extensions_mut()
        .insert(ProxyFailure::ResponseBuild);
    response
}

fn validate_backend_origin(origin: &Url) -> anyhow::Result<()> {
    anyhow::ensure!(
        matches!(origin.scheme(), "http" | "https")
            && origin.host().is_some()
            && origin.username().is_empty()
            && origin.password().is_none()
            && origin.query().is_none()
            && origin.fragment().is_none()
            && origin.path() == "/",
        "Backend origin must be an http(s) root origin without credentials"
    );
    Ok(())
}

fn proxy_client() -> anyhow::Result<Client> {
    Ok(Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .pool_max_idle_per_host(16)
        .build()?)
}

impl Proxy {
    fn unavailable(&self, failure: ProxyFailure) -> Response {
        let mut response = (
            StatusCode::BAD_GATEWAY,
            format!("{} backend unavailable", self.name),
        )
            .into_response();
        response.extensions_mut().insert(failure);
        response
    }

    pub fn new(raw_origin: &str, name: &'static str) -> anyhow::Result<Self> {
        let origin = Url::parse(raw_origin)?;
        validate_backend_origin(&origin)?;
        Ok(Self {
            client: proxy_client()?,
            origin,
            name,
        })
    }

    pub fn internal_ws_url(&self, path: &str) -> anyhow::Result<Url> {
        let mut url = self.origin.clone();
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|_| anyhow::anyhow!("invalid WebSocket scheme"))?;
        url.set_path(path);
        url.set_query(None);
        url.set_fragment(None);
        Ok(url)
    }

    fn upstream_path(kind: ProxyKind, path: &str) -> &str {
        match kind {
            ProxyKind::Api => path.strip_prefix("/api").unwrap_or(path),
            ProxyKind::Ui => path.strip_prefix("/admin").unwrap_or(path),
        }
    }

    fn without_backend_origin(&self, raw: &str) -> Option<String> {
        let parsed = Url::parse(raw).ok()?;
        if parsed.origin() != self.origin.origin()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }
        let mut relative = parsed.path().to_owned();
        if let Some(query) = parsed.query() {
            relative.push('?');
            relative.push_str(query);
        }
        if let Some(fragment) = parsed.fragment() {
            relative.push('#');
            relative.push_str(fragment);
        }
        Some(relative)
    }

    fn rewrite_location(&self, value: &HeaderValue) -> HeaderValue {
        let Ok(raw) = value.to_str() else {
            return value.clone();
        };
        let relative = self
            .without_backend_origin(raw)
            .unwrap_or_else(|| raw.to_owned());
        let rewritten = self.rewrite_location_query(&relative);
        HeaderValue::from_str(&rewritten).unwrap_or_else(|_| value.clone())
    }

    fn rewrite_location_query(&self, location: &str) -> String {
        let (path, fragment) = location.split_once('#').unwrap_or((location, ""));
        let (pathname, query) = path.split_once('?').unwrap_or((path, ""));
        let Some(query) = self.rewrite_callback_query(query) else {
            return location.to_owned();
        };
        let mut rewritten = format!("{pathname}?{query}");
        if !fragment.is_empty() {
            rewritten.push('#');
            rewritten.push_str(fragment);
        }
        rewritten
    }

    fn rewrite_callback_pair(
        &self,
        key: String,
        value: String,
        changed: &mut bool,
    ) -> (String, String) {
        let Some(replacement) = self.without_backend_origin(&value) else {
            return (key, value);
        };
        *changed = true;
        (key, replacement)
    }

    fn rewrite_callback_query(&self, query: &str) -> Option<String> {
        if query.is_empty() {
            return None;
        }
        let mut changed = false;
        let pairs = url::form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| {
                self.rewrite_callback_pair(key.into_owned(), value.into_owned(), &mut changed)
            })
            .collect::<Vec<_>>();
        changed.then(|| {
            url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs)
                .finish()
        })
    }

    fn upstream_target(&self, kind: ProxyKind, uri: &Uri) -> Url {
        let suffix = Self::upstream_path(kind, uri.path());
        let path = match kind {
            ProxyKind::Api => format!("/admin/api{suffix}"),
            ProxyKind::Ui if suffix.is_empty() => "/".to_owned(),
            ProxyKind::Ui => suffix.to_owned(),
        };
        let mut target = self.origin.clone();
        target.set_path(&path);
        target.set_query(uri.query());
        target
    }

    fn outbound_headers(incoming: &HeaderMap) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in incoming {
            if forward_request_header(name) {
                headers.append(name, value.clone());
            }
        }
        preserve_public_host(incoming, &mut headers);
        preserve_public_proto(incoming, &mut headers);
        headers
    }

    fn outbound_request(
        &self,
        parts: &Parts,
        body: Body,
        kind: ProxyKind,
    ) -> reqwest::RequestBuilder {
        self.client
            .request(parts.method.clone(), self.upstream_target(kind, &parts.uri))
            .headers(Self::outbound_headers(&parts.headers))
            .body(reqwest::Body::wrap_stream(body.into_data_stream()))
    }

    async fn send_upstream(
        &self,
        request: reqwest::RequestBuilder,
        deadline: Duration,
    ) -> Result<reqwest::Response, ProxyFailure> {
        match tokio::time::timeout(deadline, request.send()).await {
            Ok(Ok(response)) => Ok(response),
            Err(_) => Err(ProxyFailure::Timeout),
            Ok(Err(error)) => Err(transport_failure(&error)),
        }
    }

    fn upstream_response(
        &self,
        upstream: reqwest::Response,
        lease: Option<SessionLease>,
    ) -> Response {
        let status = upstream.status();
        let builder = self.response_builder(status, upstream.headers(), lease.is_some());
        let body = response_body(upstream, lease);
        build_response(builder, body, status)
    }

    fn response_builder(
        &self,
        status: StatusCode,
        headers: &HeaderMap,
        session_bound: bool,
    ) -> axum::http::response::Builder {
        let mut builder = Response::builder().status(status);
        for (name, value) in headers {
            if !forward_response_header(name, value, session_bound) {
                continue;
            }
            let value = if name == header::LOCATION {
                self.rewrite_location(value)
            } else {
                value.clone()
            };
            builder = builder.header(name, value);
        }
        if session_bound {
            builder = builder.header(header::CACHE_CONTROL, "no-store");
        }
        builder
    }

    pub async fn forward(&self, request: Request<Body>, kind: ProxyKind) -> Response {
        let (parts, body) = request.into_parts();
        let lease = match request_lease(&parts) {
            Ok(lease) => lease,
            Err(response) => return *response,
        };
        let deadline = upstream_header_timeout(kind, &parts.method, parts.uri.path());
        let outbound = self.outbound_request(&parts, body, kind);
        let upstream = match self.send_upstream(outbound, deadline).await {
            Ok(response) => response,
            Err(failure) => return self.unavailable(failure),
        };
        if !session_is_active(lease.as_ref()) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        self.upstream_response(upstream, lease)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;
    fn assert_default_timeout(kind: ProxyKind, method: Method, path: &str) {
        assert_eq!(
            upstream_header_timeout(kind, &method, path),
            Duration::from_secs(30)
        );
    }

    fn assert_non_verification_timeouts() {
        for (kind, method, path) in [
            (ProxyKind::Api, Method::GET, "/api/appium/profiles/verify"),
            (
                ProxyKind::Api,
                Method::POST,
                "/api/appium/profiles/verify-other",
            ),
            (ProxyKind::Api, Method::POST, "/api/appium/profiles"),
            (ProxyKind::Ui, Method::POST, "/api/appium/profiles/verify"),
        ] {
            assert_default_timeout(kind, method, path);
        }
    }

    #[test]
    fn appium_verification_gets_a_bounded_private_timeout_only_on_the_exact_route() {
        assert_eq!(
            upstream_header_timeout(ProxyKind::Api, &Method::POST, "/api/appium/profiles/verify"),
            Duration::from_secs(300),
        );
        assert_non_verification_timeouts();
    }

    #[test]
    fn forwarded_headers_preserve_public_origin_and_drop_hop_headers() {
        let mut incoming = HeaderMap::new();
        incoming.insert(header::HOST, "gateway.test".parse().unwrap());
        incoming.insert("x-forwarded-host", "forged.test".parse().unwrap());
        incoming.insert("x-forwarded-proto", "https".parse().unwrap());
        incoming.insert("connection", "keep-alive".parse().unwrap());
        let forwarded = Proxy::outbound_headers(&incoming);
        assert_eq!(forwarded[header::HOST], "gateway.test");
        assert_eq!(forwarded["x-forwarded-host"], "gateway.test");
        assert_eq!(forwarded["x-forwarded-proto"], "https");
        assert!(!forwarded.contains_key("connection"));
    }

    #[test]
    fn response_headers_hide_gateway_cookies_and_preserve_external_cookies() {
        let gateway = HeaderValue::from_static("__Host-briareus-session=secret; Path=/");
        let external = HeaderValue::from_static("provider-session=opaque; Path=/");
        assert!(!forward_response_header(
            &header::SET_COOKIE,
            &gateway,
            false
        ));
        assert!(forward_response_header(
            &header::SET_COOKIE,
            &external,
            false
        ));
    }

    #[test]
    fn session_responses_replace_cache_policy_and_hide_content_length() {
        let value = HeaderValue::from_static("private, max-age=60");
        assert!(!forward_response_header(
            &header::CACHE_CONTROL,
            &value,
            true
        ));
        assert!(!forward_response_header(
            &header::CONTENT_LENGTH,
            &value,
            false
        ));
    }

    #[test]
    fn backend_only_accepts_private_explicit_origin() {
        assert!(Proxy::new("http://127.0.0.1:8080", "api").is_ok());
        for invalid in [
            "file:///etc/passwd",
            "http://u:p@localhost:42",
            "http://localhost:42/path",
            "https://localhost/?token=secret",
        ] {
            assert!(Proxy::new(invalid, "api").is_err());
        }
    }
    #[test]
    fn internal_location_is_rewritten_and_external_retained() {
        let p = Proxy::new("http://api.test:8000", "api").unwrap();
        assert_eq!(
            p.rewrite_location(&HeaderValue::from_static(
                "http://api.test:8000/admin/api/users"
            )),
            "/admin/api/users"
        );
        assert_eq!(
            p.rewrite_location(&HeaderValue::from_static("https://external.test/redirect")),
            "https://external.test/redirect"
        );
    }
}
