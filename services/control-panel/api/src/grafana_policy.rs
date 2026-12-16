//! Fixed private management client. Grafana owns and enforces the policy;
//! the panel never opens its schema or caches authority.
use crate::{
    admin::ApiError,
    identity::ServiceToken,
    private_http::{PrivateHttp, strict_origin},
};
use briareus_grafana_policy::{MANAGEMENT_PATH, PolicyUpdate, Snapshot};
use reqwest::{Method, StatusCode, Url};
use std::time::Duration;

#[derive(Clone)]
pub struct GrafanaPolicyClient {
    http: PrivateHttp,
    url: Url,
}

fn policy_rejection(status: StatusCode) -> ApiError {
    match status.as_u16() {
        400 | 422 => ApiError::validation("invalid Grafana policy"),
        409 => ApiError::conflict("Grafana policy revision changed"),
        _ => ApiError::unavailable(),
    }
}

impl GrafanaPolicyClient {
    pub fn new(token: &ServiceToken) -> anyhow::Result<Self> {
        Self::at(token, "http://grafana-mcp-hand:8000")
    }

    pub(crate) fn at(token: &ServiceToken, origin: &str) -> anyhow::Result<Self> {
        let origin = strict_origin(origin, "invalid Grafana management origin")?;
        Ok(Self {
            http: PrivateHttp::new(token, Duration::from_secs(10))?,
            url: origin.join(MANAGEMENT_PATH)?,
        })
    }

    pub async fn read(&self) -> Result<Snapshot, ApiError> {
        self.request(None).await
    }

    pub async fn update(&self, policy: PolicyUpdate) -> Result<Snapshot, ApiError> {
        self.request(Some(policy)).await
    }

    async fn request(&self, policy: Option<PolicyUpdate>) -> Result<Snapshot, ApiError> {
        let method = if policy.is_some() {
            Method::PUT
        } else {
            Method::GET
        };
        let mut request = self.http.request(method, self.url.clone());
        if let Some(policy) = policy {
            request = request.json(&policy);
        }
        let snapshot: Snapshot = self
            .http
            .json(request, 256 * 1024, policy_rejection)
            .await?;
        snapshot.validate().map_err(|_| ApiError::unavailable())
    }
}
