//! Bounded private identity RPC for Control Panel.
use axum::{
    Json,
    body::{Body, to_bytes},
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use subtle::ConstantTimeEq;

use super::{
    auth::GatewayAuth,
    browser_sessions::BrowserSessions,
    contracts::{IdentityMetadata, IdentityProof},
};
use crate::application::browser_session::{TICKET_PREFIX, VerificationFailure};

pub const METADATA_PATH: &str = "/internal/identity/v1/metadata";
pub const VERIFY_PATH: &str = "/internal/identity/v1/verify";
const INTERNAL_HOST: &str = "gateway:8000";
const MAX_MESSAGE_BYTES: usize = 65536;

#[derive(Clone)]
pub struct IdentityRoutes {
    metadata: IdentityMetadata,
    service_authorization: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyRequest {
    token: String,
}

fn one_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

impl IdentityRoutes {
    pub fn new(auth: &GatewayAuth, node: &str, service_token: String) -> anyhow::Result<Self> {
        anyhow::ensure!(
            auth.verifier.is_some() && !service_token.trim().is_empty(),
            "Private Gateway service authentication is required"
        );
        let origin = auth
            .public_origin()
            .ok_or_else(|| anyhow::anyhow!("Public origin required"))?;
        Ok(Self {
            metadata: IdentityMetadata {
                version: 1,
                node_id: node.to_owned(),
                public_origin: origin.to_owned(),
            },
            service_authorization: format!("Bearer {service_token}"),
        })
    }

    pub(super) fn admission_error(&self, headers: &HeaderMap) -> Option<Response> {
        if one_header(headers, header::HOST).and_then(|v| v.to_str().ok()) != Some(INTERNAL_HOST) {
            return Some(StatusCode::NOT_FOUND.into_response());
        }
        if !one_header(headers, header::AUTHORIZATION).is_some_and(|value| {
            bool::from(
                value
                    .as_bytes()
                    .ct_eq(self.service_authorization.as_bytes()),
            )
        }) {
            let mut response = StatusCode::UNAUTHORIZED.into_response();
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"briareus-internal\""),
            );
            return Some(response);
        }
        None
    }

    pub fn metadata(&self, headers: &HeaderMap) -> Response {
        if let Some(response) = self.admission_error(headers) {
            return response;
        }
        no_store(Json(self.metadata.clone()).into_response())
    }

    pub async fn verify(
        &self,
        auth: &GatewayAuth,
        node: &str,
        sessions: Option<&BrowserSessions>,
        request: Request<Body>,
    ) -> Response {
        if let Some(response) = self.admission_error(request.headers()) {
            return response;
        }
        let Ok(body) = to_bytes(request.into_body(), MAX_MESSAGE_BYTES).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        let Ok(input) = serde_json::from_slice::<VerifyRequest>(&body) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if input.token.is_empty() || input.token.len() > 16384 {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let result = if input.token.starts_with(TICKET_PREFIX) {
            let Some(sessions) = sessions else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            sessions.verify_ticket(&input.token).await
        } else {
            let Some(verifier) = auth.verifier.as_ref() else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            verifier.verify(&input.token).await.map_err(|error| {
                match VerificationFailure::from(error) {
                    VerificationFailure::MissingGrant => StatusCode::FORBIDDEN,
                    VerificationFailure::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
                    _ => StatusCode::UNAUTHORIZED,
                }
            })
        };
        match result {
            Ok(principal) => {
                if [
                    &principal.subject,
                    &principal.username,
                    &principal.display_name,
                    &principal.client_id,
                ]
                .iter()
                .any(|v| v.is_empty() || v.chars().count() > 4096)
                    || principal.roles.len() > 256
                    || principal.scopes.len() > 256
                {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let message = IdentityProof {
                    version: 1,
                    node_id: node,
                    subject: principal.subject,
                    username: principal.username,
                    display_name: principal.display_name,
                    roles: principal.roles,
                    expires_at: principal.expires_at,
                    client_id: principal.client_id,
                    scopes: principal.scopes,
                };
                if serde_json::to_vec(&message).map_or(true, |body| body.len() > MAX_MESSAGE_BYTES)
                {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                no_store(Json(message).into_response())
            }
            Err(status) => status.into_response(),
        }
    }
}

#[cfg(test)]
mod private_audit_authorization_tests {
    use super::*;

    #[test]
    fn private_audit_reader_inherits_gateway_internal_identity_boundary() {
        let route = IdentityRoutes {
            metadata: IdentityMetadata {
                version: 1,
                node_id: "node".into(),
                public_origin: "https://example.test".into(),
            },
            service_authorization: "Bearer synthetic-service-token".into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "gateway:8000".parse().unwrap());
        assert_eq!(
            route.admission_error(&headers).unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers.insert(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
        assert_eq!(
            route.admission_error(&headers).unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers.insert(
            header::AUTHORIZATION,
            "Bearer synthetic-service-token".parse().unwrap(),
        );
        assert!(route.admission_error(&headers).is_none());
        headers.append(
            header::AUTHORIZATION,
            "Bearer synthetic-service-token".parse().unwrap(),
        );
        assert_eq!(
            route.admission_error(&headers).unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers.remove(header::AUTHORIZATION);
        headers.insert(
            header::AUTHORIZATION,
            "Bearer synthetic-service-token".parse().unwrap(),
        );
        headers.insert(header::HOST, "gateway.example".parse().unwrap());
        assert_eq!(
            route.admission_error(&headers).unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
}
