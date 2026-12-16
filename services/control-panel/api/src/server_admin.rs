//! Control Panel's authenticated client of Server-owned runtime policy.
//! The Panel never reads the Server schema or publishes its enforcement cache.
use crate::{
    admin::ApiError, identity::ServiceToken, policies::TerminalPolicy, private_http::PrivateHttp,
};
use reqwest::{Method, StatusCode, Url};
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

fn terminal_policy_rejection(status: StatusCode) -> ApiError {
    match status.as_u16() {
        409 => ApiError::conflict("Server policy changed; reload settings"),
        400 | 422 => ApiError::validation("invalid terminal policy"),
        _ => ApiError::unavailable(),
    }
}

async fn request(
    token: &ServiceToken,
    method: Method,
    body: Option<&Revisioned>,
) -> Result<Revisioned, ApiError> {
    let http =
        PrivateHttp::new(token, Duration::from_secs(10)).map_err(|_| ApiError::unavailable())?;
    let url = Url::parse(ORIGIN)
        .and_then(|origin| origin.join(PATH))
        .map_err(|_| ApiError::unavailable())?;
    let mut request = http.request(method, url);
    if let Some(policy) = body {
        request = request.json(policy);
    }
    let versioned: Revisioned = http.json(request, 4096, terminal_policy_rejection).await?;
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
