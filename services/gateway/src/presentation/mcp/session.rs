//! HTTP session admission and SSE delivery bound to the admitting principal.
use super::ProviderHttp;
use crate::application::mcp_session::{SessionOwner, token_deadline};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use futures_util::StreamExt;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use std::{collections::HashMap, sync::Arc};
use tokio::{sync::Mutex, time::Instant};
use tower::ServiceExt as TowerServiceExt;

const SESSION_HEADER: &str = "mcp-session-id";
const MAX_FRONTEND_SESSIONS: usize = 128;

pub(super) struct SessionBoundary {
    pub(super) manager: Arc<LocalSessionManager>,
    owners: Mutex<HashMap<String, SessionOwner>>,
    initialization: Mutex<()>,
}

impl SessionBoundary {
    pub(super) fn new() -> Self {
        Self {
            manager: Arc::new(LocalSessionManager::default()),
            owners: Mutex::new(HashMap::new()),
            initialization: Mutex::new(()),
        }
    }

    pub(super) async fn dispatch(
        &self,
        http: ProviderHttp,
        principal: &VerifiedPrincipal,
        mut request: Request<Body>,
    ) -> Response {
        let Some(owner) = SessionOwner::from_principal(principal) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let Some(deadline) = token_deadline(principal.expires_at) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let session = {
            let mut ids = request.headers().get_all(SESSION_HEADER).iter();
            match ids.next() {
                None => None,
                Some(value) => {
                    let Ok(id) = value.to_str() else {
                        return StatusCode::BAD_REQUEST.into_response();
                    };
                    if id.is_empty() || id.len() > 256 || ids.next().is_some() {
                        return StatusCode::BAD_REQUEST.into_response();
                    }
                    Some(id.to_owned())
                }
            }
        };
        // Never expose the verified external bearer or a browser cookie to the
        // SDK's long-lived request/session state.
        request
            .headers_mut()
            .remove(axum::http::header::AUTHORIZATION);
        request.headers_mut().remove(axum::http::header::COOKIE);
        if let Some(id) = session {
            let owned = self.owners.lock().await.get(&id) == Some(&owner);
            if !owned {
                // Do not distinguish a foreign session from an absent session.
                return StatusCode::NOT_FOUND.into_response();
            }
            let deleting = request.method() == Method::DELETE;
            let response = serve_request(http, request, deadline).await;
            if deleting && response.status().is_success() {
                self.owners.lock().await.remove(&id);
            }
            return response;
        }
        if request.method() != Method::POST {
            return serve_request(http, request, deadline).await;
        }
        // Only a sessionless POST can initialize. Serialize this small
        // admission path, never ordinary tool requests. The SDK owns idle
        // eviction; remove corresponding owner records before admitting more.
        let Ok(_init) = tokio::time::timeout_at(deadline, self.initialization.lock()).await else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        {
            let sessions = self.manager.sessions.read().await;
            let mut owners = self.owners.lock().await;
            owners.retain(|id, _| sessions.contains_key(id.as_str()));
            if sessions.len() >= MAX_FRONTEND_SESSIONS {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
        }
        let response = serve_request(http, request, deadline).await;
        if response.status().is_success()
            && let Some(id) = response
                .headers()
                .get(SESSION_HEADER)
                .and_then(|v| v.to_str().ok())
        {
            self.owners.lock().await.insert(id.to_owned(), owner);
        }
        response
    }
}

async fn serve_request(http: ProviderHttp, request: Request<Body>, deadline: Instant) -> Response {
    if Instant::now() >= deadline {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let deleting = request.method() == Method::DELETE;
    match tokio::time::timeout_at(deadline, http.oneshot(request)).await {
        Ok(Ok(response)) => {
            if Instant::now() >= deadline {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            let (mut parts, body) = response.into_parts();
            // FastMCP acknowledges successful session termination with 200.
            if deleting && parts.status == StatusCode::ACCEPTED {
                parts.status = StatusCode::OK;
            }
            // A standalone SSE connection must not keep the authority of an
            // expired bearer. Bound delivery by the admitting token's expiry,
            // not by a later request's refreshed token. No dispatched tool
            // call is retried by this guard.
            parts.headers.remove(header::CONTENT_LENGTH);
            let stream = Body::new(body)
                .into_data_stream()
                .take_until(tokio::time::sleep_until(deadline));
            Response::from_parts(parts, Body::from_stream(stream))
        }
        Ok(Err(never)) => match never {},
        Err(_) => StatusCode::UNAUTHORIZED.into_response(),
    }
}
