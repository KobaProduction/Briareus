//! Control Panel is a client of the independent Skills Manager.
pub(crate) mod routes;

use crate::{admin::ApiError, identity::ServiceToken};
use reqwest::{Client, Url};
use std::time::Duration;

#[derive(Clone)]
pub struct SkillsClient {
    http: Client,
    origin: Url,
}
impl SkillsClient {
    pub fn new(token: &ServiceToken) -> anyhow::Result<Self> {
        Self::at(token, "http://skills-manager-mcp-hand:8000")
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
            "invalid Skills Manager origin"
        );
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::AUTHORIZATION, token.header()?);
        let http = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(45))
            .build()?;
        Ok(Self { http, origin })
    }
    async fn forward(
        &self,
        method: axum::http::Method,
        path: &str,
        query: Option<&str>,
        body: axum::body::Bytes,
        operator: Option<&str>,
    ) -> Result<axum::response::Response, ApiError> {
        use axum::response::IntoResponse;
        const MAX_RESPONSE: usize = 4 * 1024 * 1024;
        let archive = method == axum::http::Method::POST
            && path
                .strip_prefix("/private/skills/sources/")
                .is_some_and(|suffix| {
                    suffix.split_once('/').is_some_and(|(source, operation)| {
                        !source.is_empty() && operation == "export"
                    })
                });
        // The router provides an exact operation allowlist. Reject encoded or
        // non-canonical path components before the origin join.
        if !path.starts_with("/private/skills/")
            || path.len() > 1024
            || path.split('/').skip(1).any(|p| {
                p.is_empty()
                    || p == "."
                    || p == ".."
                    || !p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
            || query.is_some_and(|q| q.len() > 8192)
        {
            return Err(ApiError::validation("invalid skill route"));
        }
        let mut url = self
            .origin
            .join(path)
            .map_err(|_| ApiError::validation("invalid skill route"))?;
        url.set_query(query);
        let mut request = self.http.request(method, url);
        if let Some(operator) = operator {
            request = request.header(briareus_skills_contracts::SKILLS_OPERATOR_HEADER, operator);
        }
        if !body.is_empty() {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let mut response = request.send().await.map_err(|_| ApiError::unavailable())?;
        let status = response.status();
        let download = archive && status.is_success();
        let max_response = if download {
            briareus_skills_contracts::MAX_SKILL_EXPORT_BYTES
        } else {
            MAX_RESPONSE
        };
        if download
            && response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                != Some("application/zip")
        {
            return Err(ApiError::unavailable());
        }
        if response
            .content_length()
            .is_some_and(|n| n > max_response as u64)
        {
            return Err(ApiError::unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ApiError::unavailable())?
        {
            if chunk.len() > max_response.saturating_sub(bytes.len()) {
                return Err(ApiError::unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        if download {
            if !bytes.starts_with(b"PK\x03\x04") {
                return Err(ApiError::unavailable());
            }
            return Ok((
                [
                    (axum::http::header::CONTENT_TYPE, "application/zip"),
                    (axum::http::header::CONTENT_DISPOSITION, "attachment"),
                    (axum::http::header::CACHE_CONTROL, "no-store"),
                    (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                bytes,
            )
                .into_response());
        }
        if status.is_success() {
            let json: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable())?;
            return Ok((status, axum::Json(json)).into_response());
        }
        // Only bounded, owner-defined messages are accepted; never relay
        // arbitrary transport/provider bodies or request credentials.
        let message = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_owned))
            .filter(|s| {
                matches!(
                    s.as_str(),
                    "invalid skill source or path"
                        | "invalid or unsupported marketplace manifest"
                        | "invalid skill metadata"
                        | "source or file exceeds configured limits"
                        | "skill or revision not found"
                        | "source configuration changed; reload before editing"
                        | "skill or source is not enabled and approved"
                        | "invalid read offset or chunk size"
                        | "mandatory policy references an unavailable skill"
                        | "delegated skill permission denied"
                        | "private skill export requires explicit consent"
                        | "skill paths cannot be represented safely in a portable archive"
                )
            });
        Err(match status.as_u16() {
            403 if archive
                && message.as_deref() == Some("private skill export requires explicit consent") =>
            {
                ApiError::validation("private skill export requires explicit consent")
            }
            400 | 422 => {
                ApiError::validation(message.as_deref().unwrap_or("invalid skill request"))
            }
            404 => ApiError::not_found(message.as_deref().unwrap_or("skill or revision not found")),
            409 => ApiError::conflict(message.as_deref().unwrap_or("skill registry conflict")),
            _ => ApiError::unavailable(),
        })
    }
}
