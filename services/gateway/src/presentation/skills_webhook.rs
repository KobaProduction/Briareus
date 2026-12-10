//! Bounded webhook relay: exact public route, fixed Skills Manager owner.
//! GitHub HMAC verification belongs to the Hand, never to the Gateway.
use std::{sync::OnceLock, time::Duration};

use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, HeaderName, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use reqwest::redirect::Policy;

use crate::infrastructure::discovery::GatewayDirectory;

pub const PUBLIC_PREFIX: &str = "/knowledge/skills-manager/webhooks/github/";
const INTERNAL_PREFIX: &str = "/webhooks/github/";
const MCP_PATH: &str = "/knowledge/skills-manager/mcp";
const MAX_BODY_BYTES: usize = 256 * 1024;

fn client() -> Option<&'static reqwest::Client> {
    static HTTP: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()
            .ok()
    })
    .as_ref()
}

fn one_header<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

fn github_headers(original: &HeaderMap) -> Option<HeaderMap> {
    let content_type = one_header(original, &header::CONTENT_TYPE)?;
    if content_type != "application/json" {
        return None;
    }
    let names = [
        HeaderName::from_static("x-hub-signature-256"),
        HeaderName::from_static("x-github-event"),
        HeaderName::from_static("x-github-delivery"),
    ];
    let mut selected = HeaderMap::new();
    selected.insert(header::CONTENT_TYPE, "application/json".parse().ok()?);
    for name in names {
        let value = one_header(original, &name)?;
        selected.insert(name, value.parse().ok()?);
    }
    Some(selected)
}

fn source_from_path(path: &str) -> Option<&str> {
    let source = path.strip_prefix(PUBLIC_PREFIX)?;
    if source.is_empty()
        || source.len() > 64
        || source.starts_with('-')
        || source.ends_with('-')
        || source.contains("--")
        || !source
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return None;
    }
    Some(source)
}

pub async fn forward(directory: &GatewayDirectory, request: Request<Body>) -> Response {
    let Some(source) = source_from_path(request.uri().path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let source = source.to_owned();
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if request.uri().query().is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(headers) = github_headers(request.headers()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(body) = to_bytes(request.into_body(), MAX_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Some(service) = directory.lookup(MCP_PATH).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if service.identity.id != "skills-manager" || service.failure.is_some() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let backend = directory.backend_mcp_url(&service.identity);
    let Ok(mut url) = url::Url::parse(&backend) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    url.set_path(&format!("{INTERNAL_PREFIX}{source}"));
    url.set_query(None);
    url.set_fragment(None);
    let Some(client) = client() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match client.post(url).headers(headers).body(body).send().await {
        Ok(reply) if !reply.status().is_redirection() => {
            StatusCode::from_u16(reply.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY)
                .into_response()
        }
        Ok(_) | Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn path_restricts_to_one_configured_source_without_traversal() {
        assert_eq!(
            source_from_path("/knowledge/skills-manager/webhooks/github/team-skills"),
            Some("team-skills")
        );
        for path in [
            "/knowledge/skills-manager/webhooks/github",
            "/knowledge/skills-manager/webhooks/github/",
            "/knowledge/skills-manager/webhooks/github/../private",
            "/knowledge/skills-manager/webhooks/github/team-skills/mcp",
            "/knowledge/skills-manager/webhooks/github/UPPER",
            "/knowledge/skills-manager/webhooks/github/-bad",
        ] {
            assert!(source_from_path(path).is_none());
        }
    }

    #[test]
    fn only_expected_headers_cross_gateway_boundary() {
        let mut incoming = HeaderMap::new();
        incoming.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        incoming.insert("x-hub-signature-256", "sha256=fixture".parse().unwrap());
        incoming.insert("x-github-event", "workflow_run".parse().unwrap());
        incoming.insert("x-github-delivery", "fixture".parse().unwrap());
        incoming.insert(header::AUTHORIZATION, "Bearer secret".parse().unwrap());
        incoming.insert(header::COOKIE, "some-private-cookie=1".parse().unwrap());
        let outbound = github_headers(&incoming).unwrap();
        assert_eq!(outbound.len(), 4);
        assert!(outbound.get(header::AUTHORIZATION).is_none());
        assert!(outbound.get(header::COOKIE).is_none());
        incoming.append("x-github-event", "push".parse().unwrap());
        assert!(github_headers(&incoming).is_none());
    }
}
