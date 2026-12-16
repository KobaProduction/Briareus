//! Bounded, authenticated HTTP transport for the Panel's private owner clients.
//! Owner-specific paths, payloads, response policies and errors stay with their owners.
//! No retry: a failed transport can follow an already-applied provider mutation.
use crate::{admin::ApiError, identity::ServiceToken};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url, header};
use serde::de::DeserializeOwned;
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct PrivateHttp {
    client: Client,
}

impl PrivateHttp {
    pub fn new(token: &ServiceToken, timeout: Duration) -> anyhow::Result<Self> {
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, token.header()?);
        let client = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(timeout)
            .build()?;
        Ok(Self { client })
    }

    pub fn request(&self, method: Method, url: Url) -> RequestBuilder {
        self.client.request(method, url)
    }

    pub async fn send(&self, request: RequestBuilder) -> Result<Response, ApiError> {
        request.send().await.map_err(|_| ApiError::unavailable())
    }

    pub async fn json<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        max_bytes: usize,
        on_rejection: impl FnOnce(StatusCode) -> ApiError,
    ) -> Result<T, ApiError> {
        let response = self.send(request).await?;
        if !response.status().is_success() {
            return Err(on_rejection(response.status()));
        }
        bounded_json(response, max_bytes).await
    }
}

pub(crate) fn strict_origin(origin: &str, error: &'static str) -> anyhow::Result<Url> {
    let origin = Url::parse(origin)?;
    anyhow::ensure!(
        origin.scheme() == "http"
            && origin.host_str().is_some()
            && origin.path() == "/"
            && origin.username().is_empty()
            && origin.password().is_none()
            && origin.query().is_none()
            && origin.fragment().is_none(),
        "{error}"
    );
    Ok(origin)
}

pub(crate) async fn bounded_bytes(mut response: Response, max: usize) -> Result<Vec<u8>, ApiError> {
    if response
        .content_length()
        .is_some_and(|size| size > max as u64)
    {
        return Err(ApiError::unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ApiError::unavailable())?
    {
        if chunk.len() > max.saturating_sub(bytes.len()) {
            return Err(ApiError::unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) async fn bounded_json<T: DeserializeOwned>(
    response: Response,
    max: usize,
) -> Result<T, ApiError> {
    let bytes = bounded_bytes(response, max).await?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, body::Body, http::HeaderMap, routing::get};
    use serde_json::{Value, json};

    fn fixture_router() -> Router {
        Router::new()
            .route("/echo", get(echo_authorization))
            .route("/redirect", get(redirect))
            .route("/blocked", get(rejected))
            .route("/stream", get(streamed))
    }

    async fn echo_authorization(headers: HeaderMap) -> Json<Value> {
        Json(json!({"authenticated": headers.get(header::AUTHORIZATION)
            .is_some_and(|v| v.as_bytes() == b"Bearer fixture-owner-token")}))
    }

    async fn redirect() -> (StatusCode, [(header::HeaderName, &'static str); 1]) {
        (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "/echo")],
        )
    }

    async fn rejected() -> (StatusCode, Json<Value>) {
        (
            StatusCode::CONFLICT,
            Json(json!({"error":"secret-provider-message"})),
        )
    }

    async fn streamed() -> Body {
        Body::from_stream(futures_util::stream::iter([
            Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"abcdef")),
            Ok(axum::body::Bytes::from_static(b"ghijkl")),
        ]))
    }

    async fn get_json(
        client: &PrivateHttp,
        base: &Url,
        path: &str,
        max: usize,
    ) -> Result<Value, ApiError> {
        client
            .json(
                client.request(Method::GET, base.join(path).unwrap()),
                max,
                |_| ApiError::unavailable(),
            )
            .await
    }

    async fn fixture() -> (Url, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, fixture_router()).await.unwrap();
        });
        (base, server)
    }

    fn client() -> PrivateHttp {
        let token = ServiceToken::new("fixture-owner-token").unwrap();
        PrivateHttp::new(&token, Duration::from_secs(2)).unwrap()
    }

    #[test]
    fn private_origin_rejects_credential_and_path_injection() {
        for origin in [
            "https://service:8000",
            "http://name:password@service:8000",
            "http://service:8000/other",
            "http://service:8000/?x=1",
            "http://service:8000/#fragment",
        ] {
            assert!(strict_origin(origin, "invalid origin").is_err(), "{origin}");
        }
        assert!(strict_origin("http://service:8000", "invalid origin").is_ok());
    }

    #[tokio::test]
    async fn authenticated_requests_never_follow_provider_redirects() {
        let (base, server) = fixture().await;
        let client = client();
        let echo: Value = client
            .json(
                client.request(Method::GET, base.join("/echo").unwrap()),
                128,
                |_| ApiError::unavailable(),
            )
            .await
            .unwrap();
        assert_eq!(echo["authenticated"], true);
        let response = client
            .send(client.request(Method::GET, base.join("/redirect").unwrap()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        server.abort();
    }

    #[tokio::test]
    async fn bounded_streams_and_rejections_never_leak_remote_error_bodies() {
        let (base, server) = fixture().await;
        let client = client();
        assert!(get_json(&client, &base, "/stream", 8).await.is_err());
        let request = client.request(Method::GET, base.join("/blocked").unwrap());
        let rejected = client
            .json::<Value>(request, 128, |_| {
                ApiError::conflict("owner revision changed")
            })
            .await
            .unwrap_err();
        assert_eq!(rejected.0, StatusCode::CONFLICT);
        assert_eq!(rejected.1, "owner revision changed");
        server.abort();
    }
}
