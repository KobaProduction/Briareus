//! Control Panel's authenticated client of Server-owned runtime policy.
//! The Panel never reads the Server schema or publishes its enforcement cache.
use crate::{admin::ApiError, identity::ServiceToken, policies::TerminalPolicy};
use reqwest::{
    Client, Method, Url,
    header::{AUTHORIZATION, HeaderMap},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const ORIGIN: &str = "http://server-mcp-hand:8000";
const PATH: &str = "/internal/server/terminal-policy";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revisioned {
    pub revision: i64,
    pub policy: TerminalPolicy,
}

async fn request(
    token: &ServiceToken,
    method: Method,
    body: Option<&Revisioned>,
) -> Result<Revisioned, ApiError> {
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
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| ApiError::unavailable())?;
    let url = Url::parse(ORIGIN)
        .map_err(|_| ApiError::unavailable())?
        .join(PATH)
        .map_err(|_| ApiError::unavailable())?;
    let mut req = client.request(method, url);
    if let Some(policy) = body {
        req = req.json(policy);
    }
    let mut response = req.send().await.map_err(|_| ApiError::unavailable())?;
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            409 => ApiError::conflict("Server policy changed; reload settings"),
            400 | 422 => ApiError::validation("invalid terminal policy"),
            _ => ApiError::unavailable(),
        });
    }
    if response.content_length().is_some_and(|s| s > 4096) {
        return Err(ApiError::unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ApiError::unavailable())?
    {
        if chunk.len() > 4096usize.saturating_sub(bytes.len()) {
            return Err(ApiError::unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    let versioned: Revisioned =
        serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable())?;
    if versioned.revision <= 0 {
        return Err(ApiError::unavailable());
    }
    versioned.policy.validate()?;
    Ok(versioned)
}
pub async fn read(token: &ServiceToken) -> Result<Revisioned, ApiError> {
    request(token, Method::GET, None).await
}
pub async fn update(token: &ServiceToken, policy: Revisioned) -> Result<Revisioned, ApiError> {
    request(token, Method::PUT, Some(&policy)).await
}
