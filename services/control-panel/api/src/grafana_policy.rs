//! Fixed private management client. Grafana owns and enforces the policy;
//! the panel never opens its schema or caches authority.
use crate::{admin::ApiError, identity::ServiceToken};
use briareus_grafana_policy::{MANAGEMENT_PATH, PolicyUpdate, Snapshot};
use reqwest::{Client, Method, Url};
use std::time::Duration;

#[derive(Clone)]
pub struct GrafanaPolicyClient {
    http: Client,
    url: Url,
}
impl GrafanaPolicyClient {
    pub fn new(token: &ServiceToken) -> anyhow::Result<Self> {
        Self::at(token, "http://grafana-mcp-hand:8000")
    }
    pub(crate) fn at(token: &ServiceToken, origin: &str) -> anyhow::Result<Self> {
        let origin = Url::parse(origin)?;
        anyhow::ensure!(
            origin.scheme() == "http"
                && origin.host_str().is_some()
                && origin.path() == "/"
                && origin.username().is_empty()
                && origin.password().is_none()
                && origin.query().is_none()
                && origin.fragment().is_none(),
            "invalid Grafana management origin"
        );
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::AUTHORIZATION, token.header()?);
        let http = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            http,
            url: origin.join(MANAGEMENT_PATH)?,
        })
    }
    pub async fn read(&self) -> Result<Snapshot, ApiError> {
        self.request(None).await
    }
    pub async fn update(&self, p: PolicyUpdate) -> Result<Snapshot, ApiError> {
        self.request(Some(p)).await
    }
    async fn request(&self, p: Option<PolicyUpdate>) -> Result<Snapshot, ApiError> {
        let mut request = self.http.request(
            if p.is_some() {
                Method::PUT
            } else {
                Method::GET
            },
            self.url.clone(),
        );
        if let Some(p) = p {
            request = request.json(&p);
        }
        let mut r = request.send().await.map_err(|_| ApiError::unavailable())?;
        if !r.status().is_success() {
            return Err(match r.status().as_u16() {
                400 | 422 => ApiError::validation("invalid Grafana policy"),
                409 => ApiError::conflict("Grafana policy revision changed"),
                _ => ApiError::unavailable(),
            });
        }
        const MAX: usize = 256 * 1024;
        if r.content_length().is_some_and(|n| n > MAX as u64) {
            return Err(ApiError::unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(|_| ApiError::unavailable())? {
            if chunk.len() > MAX.saturating_sub(bytes.len()) {
                return Err(ApiError::unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        let snapshot: Snapshot =
            serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable())?;
        snapshot.validate().map_err(|_| ApiError::unavailable())
    }
}
