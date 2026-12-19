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

pub(super) async fn parse_token(request: Request<Body>) -> Result<String, Response> {
    let body = to_bytes(request.into_body(), MAX_MESSAGE_BYTES)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE.into_response())?;
    let input: VerifyRequest =
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
    if input.token.is_empty() || input.token.len() > 16384 {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    Ok(input.token)
}

fn token_failure(error: VerificationFailure) -> StatusCode {
    match error {
        VerificationFailure::MissingGrant => StatusCode::FORBIDDEN,
        VerificationFailure::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::UNAUTHORIZED,
    }
}

pub(super) async fn principal_for_token(
    auth: &GatewayAuth,
    sessions: Option<&BrowserSessions>,
    token: &str,
) -> Result<briareus_oidc_verifier_rs::VerifiedPrincipal, StatusCode> {
    if token.starts_with(TICKET_PREFIX) {
        let sessions = sessions.ok_or(StatusCode::UNAUTHORIZED)?;
        return sessions.verify_ticket(token).await;
    }
    if auth.verifier.is_none() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    auth.verify_token(token)
        .await
        .map_err(|error| token_failure(VerificationFailure::from(error)))
}

fn bounded_principal(p: &briareus_oidc_verifier_rs::VerifiedPrincipal) -> bool {
    [&p.subject, &p.username, &p.display_name, &p.client_id]
        .iter()
        .all(|v| !v.is_empty() && v.chars().count() <= 4096)
        && p.roles.len() <= 256
        && p.scopes.len() <= 256
}

fn identity_proof<'a>(
    node: &'a str,
    principal: briareus_oidc_verifier_rs::VerifiedPrincipal,
) -> IdentityProof<'a> {
    IdentityProof {
        version: 1,
        node_id: node,
        subject: principal.subject,
        username: principal.username,
        display_name: principal.display_name,
        roles: principal.roles,
        expires_at: principal.expires_at,
        client_id: principal.client_id,
        scopes: principal.scopes,
    }
}

fn proof_response(node: &str, principal: briareus_oidc_verifier_rs::VerifiedPrincipal) -> Response {
    if !bounded_principal(&principal) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let proof = identity_proof(node, principal);
    if serde_json::to_vec(&proof).map_or(true, |body| body.len() > MAX_MESSAGE_BYTES) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    no_store(Json(proof).into_response())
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
        let token = match parse_token(request).await {
            Ok(token) => token,
            Err(response) => return response,
        };
        match principal_for_token(auth, sessions, &token).await {
            Ok(principal) => proof_response(node, principal),
            Err(status) => status.into_response(),
        }
    }
}

#[cfg(test)]
mod private_audit_authorization_tests {
    use super::*;

    fn identity_fixture() -> (IdentityRoutes, HeaderMap) {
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
        (route, headers)
    }

    fn assert_private_token_binding(route: &IdentityRoutes, headers: &mut HeaderMap) {
        assert_eq!(
            route.admission_error(headers).unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers.insert(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
        assert_eq!(
            route.admission_error(headers).unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers.insert(
            header::AUTHORIZATION,
            "Bearer synthetic-service-token".parse().unwrap(),
        );
        assert!(route.admission_error(headers).is_none());
    }

    fn assert_duplicate_and_foreign_host_denied(route: &IdentityRoutes, headers: &mut HeaderMap) {
        headers.append(
            header::AUTHORIZATION,
            "Bearer synthetic-service-token".parse().unwrap(),
        );
        assert_eq!(
            route.admission_error(headers).unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        headers.remove(header::AUTHORIZATION);
        headers.insert(
            header::AUTHORIZATION,
            "Bearer synthetic-service-token".parse().unwrap(),
        );
        headers.insert(header::HOST, "gateway.example".parse().unwrap());
        assert_eq!(
            route.admission_error(headers).unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn private_audit_reader_inherits_gateway_internal_identity_boundary() {
        let (route, mut headers) = identity_fixture();
        assert_private_token_binding(&route, &mut headers);
        assert_duplicate_and_foreign_host_denied(&route, &mut headers);
    }
}
