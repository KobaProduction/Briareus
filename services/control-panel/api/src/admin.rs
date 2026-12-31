//! Public administrative HTTP surface. Gateway remains the identity authority.
mod account_management;
mod dashboard;
mod gateway_audit;
mod workspace_files;

pub use account_management::ProviderAccountAdminClients;
pub use dashboard::dashboard_value;

use crate::{
    accounts::AccountError,
    dependencies::{Directory, Hands, ProviderError},
    files::{FileError, Files},
    identity::{GatewayIdentity, IdentityError, Principal},
    internal::InternalState,
    policies::PolicyError,
    snapshots::{SnapshotError, Snapshots},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Extension, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use briareus_provider_accounts::ProviderAccountError;
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct AdminDependencies {
    pub identity: GatewayIdentity,
    pub directory: Directory,
    pub hands: Hands,
    pub files: Files,
    pub snapshots: Snapshots,
    pub telemetry: crate::frontend_telemetry::Telemetry,
}

#[derive(Clone)]
pub struct AdminState {
    pub core: InternalState,
    pub identity: GatewayIdentity,
    pub directory: Directory,
    pub hands: Hands,
    pub files: Files,
    pub snapshots: Snapshots,
    pub telemetry: crate::frontend_telemetry::Telemetry,
    pub provider_account_admin: Option<ProviderAccountAdminClients>,
    pub settings_lock: Arc<Mutex<()>>,
    pub coverage_wake: Arc<tokio::sync::Notify>,
    pub(crate) statistics_history: Arc<Mutex<crate::admin_hands::statistics_history::History>>,
    verification: account_management::CandidateVerificationAdmission,
}
impl AdminState {
    pub fn new(core: InternalState, deps: AdminDependencies) -> Self {
        Self {
            core,
            identity: deps.identity,
            directory: deps.directory,
            hands: deps.hands,
            files: deps.files,
            snapshots: deps.snapshots,
            telemetry: deps.telemetry,
            provider_account_admin: None,
            settings_lock: Arc::new(Mutex::new(())),
            coverage_wake: Arc::new(tokio::sync::Notify::new()),
            statistics_history: Default::default(),
            verification: Default::default(),
        }
    }
    pub fn with_provider_account_admin(mut self, owners: ProviderAccountAdminClients) -> Self {
        self.provider_account_admin = Some(owners);
        self
    }
    pub async fn publish(&self, topic: &str, event: &str, value: Value) {
        self.core.events.publish(topic, event, value).await;
    }
}
#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);
impl ApiError {
    pub fn bad(s: &str) -> Self {
        Self(StatusCode::BAD_REQUEST, s.into())
    }
    pub fn validation(s: &str) -> Self {
        Self(StatusCode::UNPROCESSABLE_ENTITY, s.into())
    }
    pub fn unavailable() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "service unavailable".into(),
        )
    }
    pub fn provider() -> Self {
        Self(StatusCode::BAD_GATEWAY, "provider request failed".into())
    }
    pub fn not_found(s: &str) -> Self {
        Self(StatusCode::NOT_FOUND, s.into())
    }
    pub fn conflict(s: &str) -> Self {
        Self(StatusCode::CONFLICT, s.into())
    }
}
fn fallback_error_code(status: u16) -> &'static str {
    match status {
        500 => "internal_error",
        504 => "timeout",
        _ => "http_error",
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = match self.0.as_u16() {
            400 => "invalid_request",
            401 => "unauthorized",
            403 => "forbidden",
            404 => "not_found",
            409 => "conflict",
            422 => "validation_error",
            502 => "provider_unavailable",
            503 => "service_unavailable",
            status => fallback_error_code(status),
        };
        (self.0,Json(json!({"error":{"version":1,"code":code,"message":self.1,"status":self.0.as_u16()}}))).into_response()
    }
}
impl From<ProviderAccountError> for ApiError {
    fn from(error: ProviderAccountError) -> Self {
        match error {
            ProviderAccountError::Invalid => Self::validation("invalid owner policy"),
            ProviderAccountError::Conflict => {
                Self::conflict("owner policy revision changed; reload")
            }
            ProviderAccountError::Unavailable => Self::not_found("owner account unavailable"),
            _ => Self::unavailable(),
        }
    }
}
impl From<AccountError> for ApiError {
    fn from(e: AccountError) -> Self {
        match e {
            AccountError::Invalid(m) => Self::bad(m),
            AccountError::NotFound => Self::not_found("account not found"),
            AccountError::Conflict => {
                Self::conflict("account changed since it was loaded; reload before saving")
            }
            _ => Self::unavailable(),
        }
    }
}
impl From<PolicyError> for ApiError {
    fn from(e: PolicyError) -> Self {
        match e {
            PolicyError::Invalid(m) => Self::bad(m),
            PolicyError::Conflict => Self::conflict("runtime policy changed; reload"),
            _ => Self::unavailable(),
        }
    }
}
impl From<ProviderError> for ApiError {
    fn from(e: ProviderError) -> Self {
        match e {
            ProviderError::Unavailable => Self::unavailable(),
            ProviderError::SaveRefused => {
                Self::validation("Ghidra could not save changes. Project remains open.")
            }
            ProviderError::ProjectConflict => {
                Self::conflict("Ghidra project is busy or its session changed")
            }
            _ => Self::provider(),
        }
    }
}
impl From<SnapshotError> for ApiError {
    fn from(_: SnapshotError) -> Self {
        Self::unavailable()
    }
}
impl From<FileError> for ApiError {
    fn from(e: FileError) -> Self {
        match e {
            FileError::NotFound => Self::not_found("workspace path not found"),
            FileError::Limit => Self(StatusCode::PAYLOAD_TOO_LARGE, e.to_string()),
            _ => Self::bad(&e.to_string()),
        }
    }
}

pub struct Input<T>(pub T);
impl<S, T> axum::extract::FromRequest<S> for Input<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = ApiError;
    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        Json::<T>::from_request(req, state)
            .await
            .map(|Json(v)| Self(v))
            .map_err(|_| {
                ApiError(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid request body".into(),
                )
            })
    }
}

pub(crate) fn identity_error(e: IdentityError) -> Response {
    let (status, detail) = match e {
        IdentityError::Unauthorized => (StatusCode::UNAUTHORIZED, json!("unauthorized")),
        IdentityError::Denied => (StatusCode::FORBIDDEN, json!({"code":"access_denied"})),
        IdentityError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"code":"identity_unavailable"}),
        ),
        IdentityError::Origin => (StatusCode::FORBIDDEN, json!("origin rejected")),
    };
    let mut r = (status, Json(json!({"detail":detail}))).into_response();
    if status == StatusCode::UNAUTHORIZED {
        r.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    r
}
fn admin_section(path: &str) -> &str {
    path.strip_prefix("/admin/api/")
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("")
}

fn section_owner(section: &str) -> Option<&'static str> {
    match section {
        "files" | "terminal" => Some("server"),
        "browser" => Some("playwright"),
        "appium" => Some("appium"),
        "analysis" => Some("ghidra"),
        _ => None,
    }
}

fn section_session_required(section: &str) -> bool {
    matches!(section, "skills" | "appium" | "guidance" | "scheduler")
}

fn authorized_admin_session(headers: &HeaderMap, section: &str) -> bool {
    !section_session_required(section)
        || crate::identity::bearer(headers)
            .is_ok_and(|token| token.starts_with("briareus-session."))
}

async fn admit_request(
    state: &AdminState,
    method: &Method,
    headers: &HeaderMap,
    section: &str,
) -> Result<Principal, Response> {
    let identity = if matches!(*method, Method::GET | Method::HEAD) {
        state.identity.request_principal(headers).await
    } else {
        state.identity.require_mutation(headers).await
    };
    let principal = identity.map_err(identity_error)?;
    // Availability is not authority: verify the caller before probing providers.
    if !authorized_admin_session(headers, section) {
        return Err(identity_error(IdentityError::Denied));
    }
    if let Some(owner) = section_owner(section)
        && !state.directory.connected(owner).await
    {
        return Err(ApiError::unavailable().into_response());
    }
    Ok(principal)
}

async fn admission(State(state): State<AdminState>, mut req: Request, next: Next) -> Response {
    let section = admin_section(req.uri().path());
    let principal = match admit_request(&state, req.method(), req.headers(), section).await {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    req.extensions_mut().insert(principal);
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
pub fn router(s: AdminState) -> Router {
    Router::new()
        .route("/admin/api/identity", get(identity))
        .route("/admin/api/bootstrap", get(bootstrap))
        .merge(account_management::routes())
        .merge(dashboard::routes())
        .merge(gateway_audit::routes())
        .merge(workspace_files::routes())
        .merge(crate::admin_settings::routes())
        .merge(crate::admin_hands::routes())
        .merge(crate::skills::routes::admin_routes())
        .route(
            "/admin/api/telemetry",
            post(crate::frontend_telemetry::ingest).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .layer(middleware::from_fn_with_state(s.clone(), admission))
        .with_state(s)
}

async fn identity(Extension(p): Extension<Principal>) -> Json<Value> {
    Json(json!({"authenticated":true,"username":p.display_name,"subject":p.subject}))
}
async fn bootstrap(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let origin = s
        .identity
        .public_origin()
        .await
        .map_err(|_| ApiError::unavailable())?;
    let parsed = url::Url::parse(&origin).map_err(|_| ApiError::unavailable())?;
    let services = s.directory.snapshot().await;
    Ok(Json(
        json!({"product":"Briareus Control Panel API","environment":"runtime","node":{"id":s.identity.node_id(),"hostname":parsed.host_str().unwrap_or("localhost"),"origin":origin},"services":services,"checked_at":Utc::now().to_rfc3339()}),
    ))
}
