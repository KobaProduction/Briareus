//! Authenticated Panel client for the independent, owner-managed Appium registry.
//! No database access, user-selected upstream host or public MCP tool mutation.
use crate::admin::ApiError;
use reqwest::{Client, Method, Url, header};
use serde::{Deserialize, Serialize};
use std::{env, time::Duration};
use zeroize::Zeroizing;

const MANAGEMENT_PATH: &str = "/internal/appium/profiles";
const STATUS_PATH: &str = "/internal/appium/profiles/check";
const ORIGIN: &str = "http://appium-mcp-hand:8000";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub platform: String,
    pub server_url: String,
    pub device_id: String,
    pub device_name: String,
    pub app_id: String,
    pub activity: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub revision: i64,
    pub profiles: Vec<Profile>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub revision: i64,
    pub profiles: Vec<Profile>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub profile_id: String,
    pub ready: bool,
}

pub struct ManagementClient {
    http: Client,
    url: Url,
}
impl ManagementClient {
    pub fn new() -> Result<Self, ApiError> {
        // Independent, Appium-owned management credential: never reuse the
        // node-wide service token or require the panel for MCP execution.
        let secret = Zeroizing::new(
            env::var("APPIUM_MANAGEMENT_TOKEN").map_err(|_| ApiError::unavailable())?,
        );
        if secret.len() < 32 || secret.chars().any(char::is_control) {
            return Err(ApiError::unavailable());
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(secret.len() + 7));
        bytes.extend_from_slice(b"Bearer ");
        bytes.extend_from_slice(secret.as_bytes());
        let mut auth =
            header::HeaderValue::from_bytes(&bytes).map_err(|_| ApiError::unavailable())?;
        auth.set_sensitive(true);
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, auth);
        let http = Client::builder()
            .no_proxy()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| ApiError::unavailable())?;
        let url = Url::parse(ORIGIN)
            .map_err(|_| ApiError::unavailable())?
            .join(MANAGEMENT_PATH)
            .map_err(|_| ApiError::unavailable())?;
        Ok(Self { http, url })
    }
    pub async fn check(&self, profile_id: &str) -> Result<Status, ApiError> {
        if profile_id.is_empty()
            || profile_id.len() > 64
            || !profile_id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
        {
            return Err(ApiError::validation("invalid Appium profile ID"));
        }
        let mut url = self.url.clone();
        url.set_path(STATUS_PATH);
        url.query_pairs_mut().append_pair("profile_id", profile_id);
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|_| ApiError::unavailable())?;
        if !response.status().is_success() {
            return Err(ApiError::unavailable());
        }
        let body = response
            .bytes()
            .await
            .map_err(|_| ApiError::unavailable())?;
        if body.len() > 2048 {
            return Err(ApiError::unavailable());
        }
        serde_json::from_slice(&body).map_err(|_| ApiError::unavailable())
    }
    pub async fn read(&self) -> Result<Snapshot, ApiError> {
        self.request(None).await
    }
    pub async fn update(&self, update: Update) -> Result<Snapshot, ApiError> {
        self.request(Some(update)).await
    }
    async fn request(&self, update: Option<Update>) -> Result<Snapshot, ApiError> {
        let mut req = self.http.request(
            if update.is_some() {
                Method::PUT
            } else {
                Method::GET
            },
            self.url.clone(),
        );
        if let Some(update) = update {
            req = req.json(&update);
        }
        let mut response = req.send().await.map_err(|_| ApiError::unavailable())?;
        if !response.status().is_success() {
            return Err(match response.status().as_u16() {
                409 => {
                    ApiError::conflict("Appium profile changed or is reserved; reload the registry")
                }
                400 | 422 => ApiError::validation("invalid Appium device profile"),
                _ => ApiError::unavailable(),
            });
        }
        const MAX: usize = 256 * 1024;
        if response
            .content_length()
            .is_some_and(|size| size > MAX as u64)
        {
            return Err(ApiError::unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ApiError::unavailable())?
        {
            if bytes.len() + chunk.len() > MAX {
                return Err(ApiError::unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        let snapshot: Snapshot =
            serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable())?;
        if snapshot.revision < 1 || snapshot.profiles.len() > 256 {
            return Err(ApiError::unavailable());
        }
        Ok(snapshot)
    }
}
