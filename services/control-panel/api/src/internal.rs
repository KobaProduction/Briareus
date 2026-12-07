//! Private HTTP contract consumed by existing Hands and Gateway.
//! This router is not a second service and is not published by itself.
use crate::{
    accounts::{AccountError, AccountPublic, Accounts, Provider},
    audit::{Audit, AuditError, Event, EventBatch},
    identity::ServiceToken,
    policies::{GitProvider, Policies, PolicyError},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct InternalState {
    pub accounts: Accounts,
    pub policies: Policies,
    pub audit: Audit,
    pub skills: crate::skills::SkillsClient,
    pub grafana_policy: crate::grafana_policy::GrafanaPolicyClient,
    pub token: ServiceToken,
    pub events: crate::events::Events,
}
#[derive(Debug)]
struct ApiError(StatusCode, &'static str);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}
impl From<AccountError> for ApiError {
    fn from(value: AccountError) -> Self {
        match value {
            AccountError::Invalid(message) => Self(StatusCode::BAD_REQUEST, message),
            AccountError::NotFound => Self(StatusCode::NOT_FOUND, "account not found"),
            AccountError::Conflict => Self(StatusCode::CONFLICT, "account conflict"),
            _ => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "account service unavailable",
            ),
        }
    }
}
impl From<PolicyError> for ApiError {
    fn from(_: PolicyError) -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime policy unavailable",
        )
    }
}
impl From<AuditError> for ApiError {
    fn from(value: AuditError) -> Self {
        match value {
            AuditError::Invalid => Self(StatusCode::UNPROCESSABLE_ENTITY, "invalid invocation"),
            AuditError::Storage => Self(StatusCode::SERVICE_UNAVAILABLE, "audit unavailable"),
        }
    }
}
#[derive(Deserialize)]
struct OptionalProvider {
    provider: Option<Provider>,
}
#[derive(Deserialize)]
struct SelectedProvider {
    provider: Provider,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReaderSync {
    token: Zeroizing<String>,
    login: String,
}
#[derive(Serialize)]
struct SyncedReader {
    #[serde(flatten)]
    account: AccountPublic,
    login: String,
    synced: bool,
}
fn default_limit() -> i64 {
    100
}
#[derive(Deserialize)]
struct RecentQuery {
    #[serde(default = "default_limit")]
    limit: i64,
}

pub fn router(state: InternalState) -> Router {
    Router::new()
        .route("/internal/accounts", get(list_accounts))
        .route("/internal/accounts/{selector}/resolve", get(resolve))
        .route(
            "/internal/accounts/github/authenticated-reader",
            put(sync_reader),
        )
        .route("/internal/runtime-settings/terminal", get(terminal))
        .route("/internal/runtime-settings/github", get(github))
        .route("/internal/runtime-settings/gitlab", get(gitlab))
        .route("/internal/runtime-settings/grafana", get(grafana))
        .route("/internal/runtime-settings/signoz", get(signoz))
        .route("/internal/runtime-settings/browser", get(browser))
        .route(
            "/internal/runtime-settings/browser-launcher",
            get(browser_launcher),
        )
        .route("/internal/events", post(record))
        .route("/internal/events/batch", post(record_batch))
        .route("/internal/events/recent", get(recent))
        .merge(crate::skills::routes::internal_routes())
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.token.clone(),
            authorize,
        ))
        .with_state(state)
}

async fn authorize(State(token): State<ServiceToken>, request: Request, next: Next) -> Response {
    let mut response = if token.authorize(request.headers()).is_err() {
        ApiError(StatusCode::UNAUTHORIZED, "unauthorized").into_response()
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn list_accounts(
    State(s): State<InternalState>,
    Query(q): Query<OptionalProvider>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(s.accounts.list(q.provider).await?))
}
async fn resolve(
    State(s): State<InternalState>,
    Path(selector): Path<String>,
    Query(q): Query<SelectedProvider>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(s.accounts.resolve(q.provider, &selector).await?))
}
async fn sync_reader(
    State(s): State<InternalState>,
    Json(input): Json<ReaderSync>,
) -> Result<impl IntoResponse, ApiError> {
    if input.login.is_empty() || input.login.chars().count() > 128 || input.token.trim().is_empty()
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid authenticated reader",
        ));
    }
    let account = s.accounts.sync_authenticated_github(input.token).await?;
    s.events
        .publish("management.events", "account.updated", json!(account))
        .await;
    Ok(Json(SyncedReader {
        account,
        login: input.login,
        synced: true,
    }))
}
async fn terminal(State(s): State<InternalState>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(s.events.terminal_policy(&s.policies, None).await?))
}
// Keep the legacy three-flag wire shape for older Hands during rollout.
#[derive(Deserialize)]
struct GitPolicyQuery {
    #[serde(default)]
    include_commit_identity: bool,
    #[serde(default)]
    account_id: String,
}
async fn git_policy(
    s: &InternalState,
    provider: GitProvider,
    q: GitPolicyQuery,
) -> Result<Json<serde_json::Value>, ApiError> {
    let p = s.policies.git(provider).await?;
    let mut body = json!({"local_first_guidance":p.local_first_guidance,"local_git_transport_enabled":p.local_git_transport_enabled,"remote_source_mutations_enabled":p.remote_source_mutations_enabled});
    if q.include_commit_identity {
        if q.account_id.is_empty() {
            // Legacy Hands retain their former provider-wide projection while
            // rolling forward; new local operations always select an account.
            body["commit_identity"] = json!(p.commit_identity);
        } else {
            if q.account_id.len() > 256 {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "invalid account selector",
                ));
            }
            let account = s
                .accounts
                .public(
                    match provider {
                        GitProvider::Github => Provider::Github,
                        GitProvider::Gitlab => Provider::Gitlab,
                    },
                    &q.account_id,
                )
                .await?;
            if !account.enabled {
                return Err(ApiError(StatusCode::NOT_FOUND, "account not found"));
            }
            let identity = account.commit_identity.ok_or(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "account commit identity unavailable",
            ))?;
            body["commit_identity"] =
                json!({"name":identity.name,"email":identity.email,"account_id":account.id});
        }
    }
    Ok(Json(body))
}
async fn github(
    State(s): State<InternalState>,
    Query(q): Query<GitPolicyQuery>,
) -> Result<impl IntoResponse, ApiError> {
    git_policy(&s, GitProvider::Github, q).await
}
async fn gitlab(
    State(s): State<InternalState>,
    Query(q): Query<GitPolicyQuery>,
) -> Result<impl IntoResponse, ApiError> {
    git_policy(&s, GitProvider::Gitlab, q).await
}
async fn grafana(State(s): State<InternalState>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(s.policies.grafana().await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignozPolicyQuery {
    account_id: String,
    account_revision: String,
}
async fn signoz(
    State(s): State<InternalState>,
    Query(q): Query<SignozPolicyQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let a = s.accounts.public(Provider::Signoz, &q.account_id).await?;
    if !a.enabled || a.id != q.account_id || a.updated_at != q.account_revision {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "SigNoz account revision unavailable",
        ));
    }
    let p = s.policies.signoz().await?;
    let grant = p
        .grants
        .iter()
        .find(|g| g.account_id == a.id && g.account_revision == a.updated_at);
    Ok(Json(
        json!({"account_id":a.id,"account_revision":a.updated_at,
        "writes_enabled":grant.is_some(),
        "test_notifications_enabled":grant.is_some_and(|g|g.test_notifications_enabled)}),
    ))
}
async fn browser(State(s): State<InternalState>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(s.policies.browser().await?))
}
async fn browser_launcher(State(s): State<InternalState>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(s.policies.browser_launcher().await?))
}
async fn record(
    State(s): State<InternalState>,
    Json(event): Json<Event>,
) -> Result<StatusCode, ApiError> {
    let events = s.audit.record_many(vec![event]).await?;
    if !events.is_empty() {
        s.events
            .publish(
                "mcp.calls",
                "batch",
                json!({"events":events,"count":events.len()}),
            )
            .await;
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn record_batch(
    State(s): State<InternalState>,
    Json(batch): Json<EventBatch>,
) -> Result<StatusCode, ApiError> {
    let events = s.audit.record_many(batch.events).await?;
    if !events.is_empty() {
        s.events
            .publish(
                "mcp.calls",
                "batch",
                json!({"events":events,"count":events.len()}),
            )
            .await;
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn recent(
    State(s): State<InternalState>,
    Query(q): Query<RecentQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if !(1..=1000).contains(&q.limit) {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid limit"));
    }
    Ok(Json(s.audit.recent(q.limit).await?))
}
