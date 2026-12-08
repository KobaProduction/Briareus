//! Private, token-authenticated management surface owned by Playwright.
//! Control Panel is a replaceable client, never a runtime policy authority.
use crate::{
    session_policy::{Configuration, StoreError},
    sessions::{SessionError, Sessions},
    settings::Settings,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use subtle::ConstantTimeEq;

pub const PATH: &str = "/internal/playwright/administration";
#[derive(Clone)]
struct Admin {
    sessions: Sessions,
    settings: Settings,
}

#[derive(Debug)]
struct Failure(StatusCode, &'static str);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"message":self.1}))).into_response()
    }
}
impl From<SessionError> for Failure {
    fn from(e: SessionError) -> Self {
        match e {
            SessionError::Policy(StoreError::ConnectionNotArmed) => Self(
                StatusCode::CONFLICT,
                "Chrome approval not armed; administrator must enable one connection attempt for this named session",
            ),
            SessionError::State(_) => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "Valkey connection history unavailable; new Chrome approval denied",
            ),
            SessionError::Policy(StoreError::Conflict) => {
                Self(StatusCode::CONFLICT, "Playwright configuration changed")
            }
            SessionError::Policy(StoreError::NotFound) => {
                Self(StatusCode::NOT_FOUND, "browser session not found")
            }
            SessionError::Policy(StoreError::Invalid) => Self(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid Playwright configuration",
            ),
            SessionError::Policy(StoreError::StoredPayloadInvalid) => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "Stored Playwright session policy JSON is invalid; administrator repair required",
            ),
            SessionError::Policy(StoreError::StoredPolicyInvalid) => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "Stored Playwright session policy fails validation; administrator repair required",
            ),
            SessionError::Policy(StoreError::StoredRevisionMismatch) => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "Playwright session policy revision mismatch; administrator repair required",
            ),
            SessionError::Policy(StoreError::Unavailable) => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "Playwright session policy database is unavailable; verify PostgreSQL connectivity and schema",
            ),
            SessionError::TabIdentityChanged => Self(
                StatusCode::CONFLICT,
                "tab identity changed; administrator must rebind its permissions",
            ),
            SessionError::Denied => Self(
                StatusCode::FORBIDDEN,
                "browser session rights deny this operation",
            ),
            _ => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "Playwright policy or session unavailable",
            ),
        }
    }
}
impl From<StoreError> for Failure {
    fn from(e: StoreError) -> Self {
        SessionError::from(e).into()
    }
}
async fn authorize(State(expected): State<Arc<String>>, req: Request, next: Next) -> Response {
    let mut headers = req.headers().get_all(header::AUTHORIZATION).iter();
    let allowed = headers
        .next()
        .is_some_and(|v| v.as_bytes().ct_eq(expected.as_bytes()).into())
        && headers.next().is_none();
    if allowed {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}
pub fn router(sessions: Sessions, settings: Settings, token: &str) -> anyhow::Result<Router> {
    anyhow::ensure!(
        !token.is_empty(),
        "Playwright management requires a private token"
    );
    let auth = Arc::new(format!("Bearer {token}"));
    Ok(Router::new()
        .route(PATH, get(read).put(update))
        .route("/internal/playwright/administration/sessions", post(create))
        .route(
            "/internal/playwright/administration/sessions/{id}/pages",
            get(pages),
        )
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(middleware::from_fn_with_state(auth, authorize))
        .with_state(Admin { sessions, settings }))
}
async fn read(State(admin): State<Admin>) -> Result<Json<Configuration>, Failure> {
    Ok(Json(admin.sessions.configuration().await?))
}
async fn update(
    State(admin): State<Admin>,
    Json(next): Json<Configuration>,
) -> Result<Json<Configuration>, Failure> {
    Ok(Json(admin.sessions.store().replace(next).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    label: String,
    #[serde(default)]
    rights: Option<crate::session_policy::Rights>,
}
async fn create(
    State(admin): State<Admin>,
    Json(args): Json<Create>,
) -> Result<Json<Value>, Failure> {
    Ok(Json(
        serde_json::to_value(admin.sessions.create(args.label, args.rights).await?)
            .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "serialization failed"))?,
    ))
}
async fn pages(State(admin): State<Admin>, Path(id): Path<String>) -> Result<Json<Value>, Failure> {
    Ok(Json(
        admin.sessions.managed_pages(&id, &admin.settings).await?,
    ))
}
