//! Private, token-authenticated management surface owned by Playwright.
//! Control Panel is a replaceable client, never a runtime policy authority.
use crate::{
    session_policy::{Configuration, StoreError},
    sessions::{SessionError, Sessions},
    settings::Settings,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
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
const CONNECT_NOT_ARMED: Failure = Failure(
    StatusCode::CONFLICT,
    "Automatic Chrome connection attempts are disabled; enable automatic connections or permit one attempt in session settings",
);
const CREATION_DENIED: Failure = Failure(
    StatusCode::FORBIDDEN,
    "agent session creation is disabled; enable global automatic creation or grant a five-minute window",
);
const INVALID_PAYLOAD: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "Stored Playwright session policy JSON is invalid; administrator repair required",
);
const INVALID_POLICY: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "Stored Playwright session policy fails validation; administrator repair required",
);
const REVISION_MISMATCH: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "Playwright session policy revision mismatch; administrator repair required",
);
const DATABASE_UNAVAILABLE: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "Playwright session policy database is unavailable; verify PostgreSQL connectivity and schema",
);

fn storage_failure(error: StoreError) -> Failure {
    match error {
        StoreError::ConnectionNotArmed => CONNECT_NOT_ARMED,
        StoreError::CreationDenied => CREATION_DENIED,
        StoreError::Conflict => Failure(StatusCode::CONFLICT, "Playwright configuration changed"),
        StoreError::NotFound => Failure(StatusCode::NOT_FOUND, "browser session not found"),
        StoreError::Invalid => Failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid Playwright configuration",
        ),
        StoreError::StoredPayloadInvalid => INVALID_PAYLOAD,
        StoreError::StoredPolicyInvalid => INVALID_POLICY,
        StoreError::StoredRevisionMismatch => REVISION_MISMATCH,
        StoreError::Unavailable => DATABASE_UNAVAILABLE,
    }
}

const STATE_UNAVAILABLE: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "Valkey connection history unavailable; new Chrome approval denied",
);
const TAB_IDENTITY_CONFLICT: Failure = Failure(
    StatusCode::CONFLICT,
    "tab identity changed; administrator must rebind its permissions",
);
const RIGHTS_DENIED: Failure = Failure(
    StatusCode::FORBIDDEN,
    "browser session rights deny this operation",
);
const SESSION_UNAVAILABLE: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "Playwright policy or session unavailable",
);

impl From<SessionError> for Failure {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Policy(error) => storage_failure(error),
            SessionError::State(_) => STATE_UNAVAILABLE,
            SessionError::TabIdentityChanged => TAB_IDENTITY_CONFLICT,
            SessionError::Denied => RIGHTS_DENIED,
            _ => SESSION_UNAVAILABLE,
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
fn configuration_routes() -> Router<Admin> {
    Router::new()
        .route(PATH, get(read).put(update))
        .route(
            "/internal/playwright/administration/prompt",
            axum::routing::put(update_prompt),
        )
        .merge(policy_configuration_routes())
}

fn policy_configuration_routes() -> Router<Admin> {
    Router::new()
        .route(
            "/internal/playwright/administration/creation-policy",
            axum::routing::put(creation_policy),
        )
        .route(
            "/internal/playwright/administration/runtime-sessions",
            get(runtime_sessions),
        )
        .route(
            "/internal/playwright/administration/lease-policy",
            axum::routing::put(lease_policy),
        )
        .route(
            "/internal/playwright/administration/creation-window",
            axum::routing::post(creation_window),
        )
}

fn session_routes() -> Router<Admin> {
    Router::new()
        .route(
            "/internal/playwright/administration/sessions/{id}",
            get(session).put(update_session).delete(delete_session),
        )
        .route(
            "/internal/playwright/administration/sessions/{id}/pages",
            get(pages),
        )
}

pub fn router(sessions: Sessions, settings: Settings, token: &str) -> anyhow::Result<Router> {
    anyhow::ensure!(
        !token.is_empty(),
        "Playwright management requires a private token"
    );
    let auth = Arc::new(format!("Bearer {token}"));
    Ok(configuration_routes()
        .merge(session_routes())
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(middleware::from_fn_with_state(auth, authorize))
        .with_state(Admin { sessions, settings }))
}
/// Keep legacy Control Panel API clients functional during independently
/// triggered Hand/API rollouts. New clients opt in to the extended payload.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ReadOptions {
    include_lease_policy: bool,
}
fn versioned_configuration(
    config: Configuration,
    options: ReadOptions,
) -> Result<Json<Value>, Failure> {
    let mut value = serde_json::to_value(config)
        .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "serialization failed"))?;
    if !options.include_lease_policy {
        value.as_object_mut().unwrap().remove("lease_policy");
    }
    Ok(Json(value))
}
async fn read(
    State(admin): State<Admin>,
    Query(options): Query<ReadOptions>,
) -> Result<Json<Value>, Failure> {
    versioned_configuration(admin.sessions.configuration().await?, options)
}
async fn update(
    State(admin): State<Admin>,
    Query(options): Query<ReadOptions>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, Failure> {
    let has_lease = payload.get("lease_policy").is_some();
    let mut next: Configuration = serde_json::from_value(payload).map_err(|_| {
        Failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid Playwright configuration",
        )
    })?;
    if !has_lease {
        // Old clients never owned the new policy and must not overwrite it.
        next.lease_policy = admin.sessions.configuration().await?.lease_policy;
    }
    versioned_configuration(admin.sessions.replace_configuration(next).await?, options)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptUpdate {
    prompt_english: String,
}

async fn update_prompt(
    State(admin): State<Admin>,
    Query(options): Query<ReadOptions>,
    Json(input): Json<PromptUpdate>,
) -> Result<Json<Value>, Failure> {
    versioned_configuration(
        admin.sessions.replace_prompt(input.prompt_english).await?,
        options,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreationPolicy {
    revision: i32,
    enabled: bool,
}
async fn creation_policy(
    State(admin): State<Admin>,
    Query(options): Query<ReadOptions>,
    Json(input): Json<CreationPolicy>,
) -> Result<Json<Value>, Failure> {
    versioned_configuration(
        admin
            .sessions
            .set_creation_enabled(input.revision, input.enabled)
            .await?,
        options,
    )
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreationWindow {
    revision: i32,
    enabled: bool,
}
async fn creation_window(
    State(admin): State<Admin>,
    Query(options): Query<ReadOptions>,
    Json(input): Json<CreationWindow>,
) -> Result<Json<Value>, Failure> {
    versioned_configuration(
        admin
            .sessions
            .set_creation_window(input.revision, input.enabled)
            .await?,
        options,
    )
}
async fn runtime_sessions(State(admin): State<Admin>) -> Result<Json<Value>, Failure> {
    Ok(Json(admin.sessions.list().await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateLeasePolicy {
    revision: i32,
    policy: crate::session_policy::BrowserLeasePolicy,
}
async fn lease_policy(
    State(admin): State<Admin>,
    Json(input): Json<UpdateLeasePolicy>,
) -> Result<Json<Configuration>, Failure> {
    Ok(Json(
        admin
            .sessions
            .set_lease_policy(input.revision, input.policy)
            .await?,
    ))
}
async fn session(
    State(admin): State<Admin>,
    Path(id): Path<String>,
) -> Result<Json<Value>, Failure> {
    Ok(Json(
        serde_json::to_value(admin.sessions.configuration().await?.session(&id)?)
            .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "serialization failed"))?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSession {
    revision: i32,
    session: crate::session_policy::Session,
}
async fn update_session(
    State(admin): State<Admin>,
    Path(id): Path<String>,
    Json(args): Json<UpdateSession>,
) -> Result<Json<crate::session_policy::Session>, Failure> {
    Ok(Json(
        admin
            .sessions
            .update_session(&id, args.revision, args.session)
            .await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteSession {
    revision: i32,
}
async fn delete_session(
    State(admin): State<Admin>,
    Path(id): Path<String>,
    Json(args): Json<DeleteSession>,
) -> Result<Json<Value>, Failure> {
    admin.sessions.delete(&id, args.revision).await?;
    Ok(Json(json!({"deleted": true})))
}
async fn pages(State(admin): State<Admin>, Path(id): Path<String>) -> Result<Json<Value>, Failure> {
    Ok(Json(
        admin.sessions.managed_pages(&id, &admin.settings).await?,
    ))
}

#[cfg(test)]
mod lease_versioning_tests {
    use super::*;
    use crate::session_policy::BrowserLeasePolicy;

    fn lease_config() -> Configuration {
        Configuration {
            lease_policy: BrowserLeasePolicy {
                idle_close_enabled: true,
                idle_timeout_seconds: 7299,
            },
            ..Configuration::default()
        }
    }

    #[test]
    fn old_panel_api_never_receives_unknown_lease_policy_fields() {
        let config = lease_config();
        let old_json = versioned_configuration(config.clone(), ReadOptions::default())
            .unwrap()
            .0;
        assert!(old_json.get("lease_policy").is_none());
        let new_json = versioned_configuration(
            config,
            ReadOptions {
                include_lease_policy: true,
            },
        )
        .unwrap()
        .0;
        assert_eq!(new_json["lease_policy"]["idle_timeout_seconds"], 7299);
    }

    #[test]
    fn unknown_lease_query_options_remain_fail_closed() {
        let invalid = serde_json::from_value::<ReadOptions>(json!({"unexpected":true}));
        assert!(invalid.is_err(), "unknown query options remain fail closed");
    }
}
