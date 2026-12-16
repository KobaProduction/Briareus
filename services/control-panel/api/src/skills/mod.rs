//! Control Panel is an authenticated administrative client of the Skills Manager.
//! Only the Hand owns the registry. This adapter enforces its proxy boundary.
pub(crate) mod routes;

use crate::{
    admin::ApiError,
    identity::ServiceToken,
    private_http::{PrivateHttp, bounded_bytes, strict_origin},
};
use axum::{
    body::Bytes,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use reqwest::Url;
use serde_json::Value;
use std::time::Duration;

const MAX_JSON_RESPONSE: usize = 4 * 1024 * 1024;
const SAFE_SKILL_ERRORS: &[&str] = &[
    "invalid skill source or path",
    "invalid or unsupported marketplace manifest",
    "invalid skill metadata",
    "source or file exceeds configured limits",
    "skill or revision not found",
    "source configuration changed; reload before editing",
    "skill or source is not enabled and approved",
    "invalid read offset or chunk size",
    "mandatory policy references an unavailable skill",
    "delegated skill permission denied",
    "private skill export requires explicit consent",
    "skill paths cannot be represented safely in a portable archive",
];

pub(super) struct ForwardRequest<'a> {
    pub method: Method,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub body: Bytes,
    pub operator: Option<&'a str>,
}

struct SkillsRoute {
    url: Url,
    export: bool,
}

impl SkillsRoute {
    fn valid_path(path: &str, query: Option<&str>) -> bool {
        path.starts_with("/private/skills/")
            && path.len() <= 1024
            && path.split('/').skip(1).all(Self::valid_segment)
            && query.is_none_or(|value| value.len() <= 8192)
    }

    fn valid_segment(segment: &str) -> bool {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }

    fn is_export(method: &Method, path: &str) -> bool {
        method == Method::POST
            && path
                .strip_prefix("/private/skills/sources/")
                .is_some_and(|suffix| {
                    suffix.split_once('/').is_some_and(|(source, operation)| {
                        !source.is_empty() && operation == "export"
                    })
                })
    }

    fn parse(
        origin: &Url,
        method: &Method,
        path: &str,
        query: Option<&str>,
    ) -> Result<Self, ApiError> {
        if !Self::valid_path(path, query) {
            return Err(ApiError::validation("invalid skill route"));
        }
        let mut url = origin
            .join(path)
            .map_err(|_| ApiError::validation("invalid skill route"))?;
        url.set_query(query);
        Ok(Self {
            url,
            export: Self::is_export(method, path),
        })
    }

    fn limit(&self) -> usize {
        if self.export {
            briareus_skills_contracts::MAX_SKILLS_PROXY_BYTES
        } else {
            MAX_JSON_RESPONSE
        }
    }
}

#[derive(Clone)]
pub struct SkillsClient {
    http: PrivateHttp,
    origin: Url,
}

impl SkillsClient {
    pub fn new(token: &ServiceToken) -> anyhow::Result<Self> {
        Self::at(token, "http://skills-manager-mcp-hand:8000")
    }

    pub(crate) fn at(token: &ServiceToken, origin: &str) -> anyhow::Result<Self> {
        Ok(Self {
            http: PrivateHttp::new(token, Duration::from_secs(45))?,
            origin: strict_origin(origin, "invalid Skills Manager origin")?,
        })
    }

    pub(super) async fn forward(&self, input: ForwardRequest<'_>) -> Result<Response, ApiError> {
        let route = SkillsRoute::parse(&self.origin, &input.method, input.path, input.query)?;
        let max_bytes = route.limit();
        let mut request = self.http.request(input.method, route.url);
        if let Some(operator) = input.operator {
            request = request.header(briareus_skills_contracts::SKILLS_OPERATOR_HEADER, operator);
        }
        if !input.body.is_empty() {
            request = request
                .header(header::CONTENT_TYPE, "application/json")
                .body(input.body);
        }
        let response = self.http.send(request).await?;
        Self::forward_response(response, route.export, max_bytes).await
    }

    async fn forward_response(
        response: reqwest::Response,
        export: bool,
        max_bytes: usize,
    ) -> Result<Response, ApiError> {
        Self::validate_export_content_type(&response, export)?;
        let status = response.status();
        let bytes = bounded_bytes(response, max_bytes).await?;
        Self::render_response(status, export, bytes)
    }

    fn validate_export_content_type(
        response: &reqwest::Response,
        export: bool,
    ) -> Result<(), ApiError> {
        if export
            && response.status().is_success()
            && response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                != Some("application/zip")
        {
            return Err(ApiError::unavailable());
        }
        Ok(())
    }

    fn render_response(
        status: StatusCode,
        export: bool,
        bytes: Vec<u8>,
    ) -> Result<Response, ApiError> {
        if export && status.is_success() {
            return Self::export_response(bytes);
        }
        if status.is_success() {
            let json: Value =
                serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable())?;
            return Ok((status, axum::Json(json)).into_response());
        }
        Err(Self::rejection(status, export, &bytes))
    }

    fn export_response(bytes: Vec<u8>) -> Result<Response, ApiError> {
        if !bytes.starts_with(b"PK\x03\x04") {
            return Err(ApiError::unavailable());
        }
        Ok((
            [
                (header::CONTENT_TYPE, "application/zip"),
                (header::CONTENT_DISPOSITION, "attachment"),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response())
    }

    fn approved_message(bytes: &[u8]) -> Option<String> {
        let value: Value = serde_json::from_slice(bytes).ok()?;
        let message = value["message"].as_str()?;
        SAFE_SKILL_ERRORS
            .contains(&message)
            .then(|| message.to_owned())
    }

    fn rejection(status: StatusCode, export: bool, bytes: &[u8]) -> ApiError {
        let message = Self::approved_message(bytes);
        let text = message.as_deref();
        match status.as_u16() {
            403 if export && text == Some("private skill export requires explicit consent") => {
                ApiError::validation("private skill export requires explicit consent")
            }
            400 | 422 => ApiError::validation(text.unwrap_or("invalid skill request")),
            404 => ApiError::not_found(text.unwrap_or("skill or revision not found")),
            409 => ApiError::conflict(text.unwrap_or("skill registry conflict")),
            _ => ApiError::unavailable(),
        }
    }
}
