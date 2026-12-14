//! Gateway MCP forwarding: authenticated admission, discovery and relay.
use super::*;
use crate::infrastructure::discovery::{DiscoveryFailure, ServiceAvailability};

fn with_phase(mut response: Response, phases: McpPhases) -> Response {
    response.extensions_mut().insert(phases);
    response
}

fn unavailable(
    service: &ServiceAvailability,
    failure: DiscoveryFailure,
    phases: McpPhases,
) -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(ServiceUnavailable {
            code: "service_unavailable",
            service: service.identity.id.clone(),
        }),
    )
        .into_response();
    response
        .extensions_mut()
        .insert(ProxyFailure::Discovery(failure));
    with_phase(response, phases)
}

fn challenge(state: &AppState, service: &ServiceAvailability, bearer: bool) -> header::HeaderValue {
    state
        .auth
        .challenge(&service.identity, bearer)
        .and_then(|raw| header::HeaderValue::from_str(&raw).ok())
        .unwrap_or_else(|| header::HeaderValue::from_static("Bearer"))
}

fn challenge_unauthorized(
    state: &AppState,
    service: &ServiceAvailability,
    bearer_present: bool,
    mut response: Response,
) -> Response {
    if response.status() == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            challenge(state, service, bearer_present),
        );
    }
    response
}

async fn verified_principal(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Result<briareus_oidc_verifier_rs::VerifiedPrincipal, StatusCode> {
    let token = auth::bearer_token(headers).ok_or(StatusCode::UNAUTHORIZED)?;
    if token.starts_with(TICKET_PREFIX) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    state
        .auth
        .verify_token(token)
        .await
        .map_err(|error| state.auth.token_failure_status(&error))
}

async fn forward(
    state: &AppState,
    service: &ServiceAvailability,
    request: Request<Body>,
    phases: &mut McpPhases,
) -> Response {
    let started = Instant::now();
    let principal = verified_principal(state, request.headers()).await;
    phases.authorization = Some(started.elapsed());
    let principal = match principal {
        Ok(principal) => principal,
        Err(status) => return status.into_response(),
    };
    let started = Instant::now();
    let url = state.directory.backend_mcp_url(&service.identity);
    let response = state
        .mcp
        .handle(service.identity.clone(), url, &principal, request)
        .await;
    phases.relay = Some(started.elapsed());
    response
}

fn admission_failure(
    state: &AppState,
    request: &Request<Body>,
    service: &ServiceAvailability,
    phases: McpPhases,
) -> Option<Response> {
    if let Err(status) = state.auth.validate_mcp_headers(request.headers()) {
        return Some(with_phase(status.into_response(), phases));
    }
    service
        .failure
        .map(|failure| unavailable(service, failure, phases))
}

pub(super) async fn route(state: &AppState, request: Request<Body>) -> Response {
    let mut phases = McpPhases::default();
    let started = Instant::now();
    let service = state.directory.lookup(request.uri().path()).await;
    phases.discovery = Some(started.elapsed());
    let Some(service) = service else {
        return with_phase(StatusCode::NOT_FOUND.into_response(), phases);
    };
    if let Some(rejected) = admission_failure(state, &request, &service, phases) {
        return rejected;
    }
    let bearer = request.headers().contains_key(header::AUTHORIZATION);
    let response = forward(state, &service, request, &mut phases).await;
    with_phase(
        challenge_unauthorized(state, &service, bearer, response),
        phases,
    )
}
