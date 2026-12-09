//! Authenticated panel proxy to Playwright-owned persisted configuration.
//! No panel database access and no runtime dependency in the Hand.
use crate::{admin::ApiError, identity::ServiceToken};
use reqwest::{
    Client, Method, Url,
    header::{AUTHORIZATION, HeaderMap},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const ORIGIN: &str = "http://playwright-mcp-hand:8000";
const PATH: &str = "/internal/playwright/administration";
const MAX_RESPONSE: usize = 2 * 1024 * 1024;
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rights {
    pub read: bool,
    pub navigate: bool,
    pub interact: bool,
    pub developer: bool,
    pub files: bool,
    pub unsafe_code: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TabRights {
    pub page_id: String,
    pub rights: Rights,
}
fn default_auto_connect() -> bool {
    true
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: String,
    pub label: String,
    pub rights: Rights,
    #[serde(default)]
    pub connection_armed: bool,
    #[serde(default = "default_auto_connect")]
    pub auto_connect: bool,
    pub tabs: Vec<TabRights>,
}
/// Same validated administrative policy type as the Panel settings editor.
/// Its serialized shape also matches Playwright's owner-local runtime policy.
pub type ExternalRuntimePolicy = crate::policies::BrowserPolicy;
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserLeasePolicy {
    pub idle_close_enabled: bool,
    pub idle_timeout_seconds: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub revision: i32,
    pub prompt_english: String,
    pub external_mcp_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_runtime_policy: Option<ExternalRuntimePolicy>,
    pub session_defaults: Rights,
    #[serde(default)]
    pub agent_session_creation_enabled: bool,
    #[serde(default)]
    pub creation_window_until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_policy: Option<BrowserLeasePolicy>,
    pub sessions: Vec<Session>,
}

struct ClientConfig {
    client: Client,
    base: Url,
}
impl ClientConfig {
    fn new(token: &ServiceToken) -> Result<Self, ApiError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            token.header().map_err(|_| ApiError::unavailable())?,
        );
        let client = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| ApiError::unavailable())?;
        let base = Url::parse(ORIGIN).map_err(|_| ApiError::unavailable())?;
        Ok(Self { client, base })
    }
    async fn request<T: serde::de::DeserializeOwned, B: Serialize>(
        &self,
        method: Method,
        path: &str,
        payload: Option<&B>,
    ) -> Result<T, ApiError> {
        let url = self
            .base
            .join(path)
            .map_err(|_| ApiError::bad("invalid management path"))?;
        let mut req = self.client.request(method, url);
        if let Some(payload) = payload {
            req = req.json(payload)
        }
        let mut res = req.send().await.map_err(|_| ApiError::unavailable())?;
        if !res.status().is_success() {
            return Err(match res.status().as_u16() {
                400 | 422 => ApiError::validation("invalid Playwright configuration"),
                409 => ApiError::conflict("Playwright configuration changed; reload before saving"),
                404 => ApiError::not_found("browser session not found"),
                403 => ApiError::bad("browser session is not permitted"),
                _ => ApiError::unavailable(),
            });
        }
        if res
            .content_length()
            .is_some_and(|s| s > MAX_RESPONSE as u64)
        {
            return Err(ApiError::unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|_| ApiError::unavailable())? {
            if chunk.len() > MAX_RESPONSE.saturating_sub(bytes.len()) {
                return Err(ApiError::unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable())
    }
}
pub async fn read(token: &ServiceToken) -> Result<Configuration, ApiError> {
    ClientConfig::new(token)?
        .request::<_, ()>(
            Method::GET,
            &format!("{PATH}?include_lease_policy=true"),
            None,
        )
        .await
}
pub async fn update(token: &ServiceToken, input: Configuration) -> Result<Configuration, ApiError> {
    ClientConfig::new(token)?
        .request(
            Method::PUT,
            &format!("{PATH}?include_lease_policy=true"),
            Some(&input),
        )
        .await
}
pub async fn creation_policy(
    token: &ServiceToken,
    revision: i32,
    enabled: bool,
) -> Result<Configuration, ApiError> {
    ClientConfig::new(token)?
        .request(
            Method::PUT,
            &format!("{PATH}/creation-policy?include_lease_policy=true"),
            Some(&serde_json::json!({"revision":revision,"enabled":enabled})),
        )
        .await
}
pub async fn runtime_sessions(token: &ServiceToken) -> Result<serde_json::Value, ApiError> {
    ClientConfig::new(token)?
        .request::<_, ()>(Method::GET, &format!("{PATH}/runtime-sessions"), None)
        .await
}
pub async fn lease_policy(
    token: &ServiceToken,
    revision: i32,
    policy: BrowserLeasePolicy,
) -> Result<Configuration, ApiError> {
    ClientConfig::new(token)?
        .request(
            Method::PUT,
            &format!("{PATH}/lease-policy"),
            Some(&serde_json::json!({"revision":revision,"policy":policy})),
        )
        .await
}
pub async fn creation_window(
    token: &ServiceToken,
    revision: i32,
    enabled: bool,
) -> Result<Configuration, ApiError> {
    ClientConfig::new(token)?
        .request(
            Method::POST,
            &format!("{PATH}/creation-window?include_lease_policy=true"),
            Some(&serde_json::json!({"revision":revision,"enabled":enabled})),
        )
        .await
}
pub async fn session(token: &ServiceToken, session_id: &str) -> Result<Session, ApiError> {
    ClientConfig::new(token)?
        .request::<_, ()>(Method::GET, &format!("{PATH}/sessions/{session_id}"), None)
        .await
}
pub async fn update_session(
    token: &ServiceToken,
    session_id: &str,
    revision: i32,
    session: Session,
) -> Result<Session, ApiError> {
    ClientConfig::new(token)?
        .request(
            Method::PUT,
            &format!("{PATH}/sessions/{session_id}"),
            Some(&serde_json::json!({"revision":revision,"session":session})),
        )
        .await
}
pub async fn delete_session(
    token: &ServiceToken,
    session_id: &str,
    revision: i32,
) -> Result<serde_json::Value, ApiError> {
    ClientConfig::new(token)?
        .request(
            Method::DELETE,
            &format!("{PATH}/sessions/{session_id}"),
            Some(&serde_json::json!({"revision":revision})),
        )
        .await
}
pub async fn pages(token: &ServiceToken, session_id: &str) -> Result<serde_json::Value, ApiError> {
    if !session_id.starts_with("bs_")
        || session_id.len() > 64
        || !session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(ApiError::bad("invalid browser session ID"));
    }
    ClientConfig::new(token)?
        .request::<_, ()>(
            Method::GET,
            &format!("{PATH}/sessions/{session_id}/pages"),
            None,
        )
        .await
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn panel_proxy_preserves_playwright_owned_external_runtime_metadata() {
        let rights = json!({
            "read": true, "navigate": true, "interact": true,
            "developer": false, "files": false, "unsafe_code": false
        });
        let value = json!({
            "revision": 6,
            "prompt_english": "Use Internal by default.",
            "external_mcp_url": "http://127.0.0.1:8931/mcp",
            "session_defaults": rights,
            "agent_session_creation_enabled": false,
            "creation_window_until": null,
            "sessions": [],
            "external_runtime_policy": {
                "external_enabled": true,
                "external_mcp_url": "http://127.0.0.1:8931/mcp",
                "call_timeout_seconds": 300,
                "auto_disconnect_enabled": false,
                "idle_timeout_seconds": 300,
                "profile_dir_name": "Default",
                "extension_token_configured": false
            }
        });
        let parsed: Configuration = serde_json::from_value(value.clone()).unwrap();
        let serialized = serde_json::to_value(parsed).unwrap();
        assert_eq!(serialized, value);
    }
}
