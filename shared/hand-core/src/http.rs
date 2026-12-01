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

#[derive(Clone)]
pub struct JsonHttp {
    client: Client,
    origin: Url,
    auth: Option<(HeaderName, HeaderValue)>,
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
        })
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
            .client
            .post(url)
            .headers(headers)
            .json(payload)
            .send()
            .await
            .map_err(|_| HandError::Transport)?;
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
        let response = request.send().await.map_err(|_| HandError::Transport)?;
        let status = response.status().as_u16();
        match status {
            200 => bounded_bytes(response, max_bytes).await,
            401 => Err(HandError::Unauthorized),
            403 => Err(HandError::Forbidden),
            status if redirect(status) => public_https(location(&response)?, max_bytes).await,
            status => Err(HandError::UpstreamStatus(status)),
        }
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

    /// Same bounded transport, with exact success status and opaque selectors.
    pub async fn json_response(
        &self,
        method: Method,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        payload: Option<&Value>,
    ) -> Result<JsonResponse, HandError> {
        let url = self.typed_target(segments, query)?;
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
        let response = request.send().await.map_err(|_| HandError::Transport)?;
        let status = response.status();
        if status.as_u16() == 401 {
            return Err(HandError::Unauthorized);
        }
        if status.as_u16() == 403 {
            return Err(HandError::Forbidden);
        }
        if !status.is_success() {
            return Err(HandError::UpstreamStatus(status.as_u16()));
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
        let bytes = crate::download::bounded_bytes(response, MAX_RESPONSE_BYTES).await?;
        let body = serde_json::from_slice(&bytes).map_err(|_| HandError::InvalidResponse)?;
        Ok(JsonResponse {
            status: status.as_u16(),
            body,
            next_page,
            total,
            total_pages,
        })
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
