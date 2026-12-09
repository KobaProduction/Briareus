//! Public administrative HTTP surface. Gateway remains the identity authority.
use crate::{
    accounts::{AccountError, AccountPayload, Provider, owner_mutation},
    audit::{AuditError, Filter, Status},
    dependencies::{Directory, Hands, ProviderError},
    files::{FileError, Files},
    identity::{GatewayIdentity, IdentityError, Principal},
    internal::InternalState,
    policies::PolicyError,
    provider_verify,
    snapshots::{OVERVIEW, SnapshotError, Snapshots, WORKSPACE, analysis_summary},
};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Extension, Multipart, Path, Query, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event as SseEvent, KeepAlive},
    },
    routing::{delete, get, post, put},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use briareus_owner_accounts::{Owner, OwnerAdminClient, OwnerError};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    convert::Infallible,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Semaphore},
};

#[derive(Clone)]
pub struct OwnerClients {
    pub github: OwnerAdminClient,
    pub gitlab: OwnerAdminClient,
    pub coolify: OwnerAdminClient,
    pub grafana: OwnerAdminClient,
    pub signoz: OwnerAdminClient,
}
impl OwnerClients {
    pub fn new(service_token: &str) -> Result<Self, OwnerError> {
        Ok(Self {
            github: OwnerAdminClient::new(Owner::Github, service_token)?,
            gitlab: OwnerAdminClient::new(Owner::Gitlab, service_token)?,
            coolify: OwnerAdminClient::new(Owner::Coolify, service_token)?,
            grafana: OwnerAdminClient::new(Owner::Grafana, service_token)?,
            signoz: OwnerAdminClient::new(Owner::Signoz, service_token)?,
        })
    }

    pub fn provider(&self, provider: Provider) -> &OwnerAdminClient {
        match provider {
            Provider::Github => &self.github,
            Provider::Gitlab => &self.gitlab,
            Provider::Coolify => &self.coolify,
            Provider::Grafana => &self.grafana,
            Provider::Signoz => &self.signoz,
        }
    }

    pub async fn list(
        &self,
        provider: Option<Provider>,
    ) -> Result<crate::accounts::AccountList, OwnerError> {
        let mut accounts = Vec::new();
        for p in Provider::ALL {
            if provider.is_none_or(|selected| selected == p) {
                for row in self.provider(p).list().await? {
                    accounts.push(owner_public_to_panel(row).map_err(|_| OwnerError::Storage)?);
                }
            }
        }
        Ok(crate::accounts::AccountList {
            count: accounts.len(),
            accounts,
        })
    }
}

fn owner_public_to_panel(
    account: briareus_owner_accounts::AccountPublic,
) -> Result<crate::accounts::AccountPublic, serde_json::Error> {
    let mut value = serde_json::to_value(&account)?;
    if let Some(obj) = value.as_object_mut() {
        obj.remove("revision");
        if let Some(commit) = obj
            .get_mut("commit_identity")
            .and_then(Value::as_object_mut)
        {
            commit.remove("account_id");
        }
    }
    serde_json::from_value(value)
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
    pub owners: Option<OwnerClients>,
    pub settings_lock: Arc<Mutex<()>>,
    pub coverage_wake: Arc<tokio::sync::Notify>,
    verify_slots: Arc<Semaphore>,
    verify_attempts: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}
impl AdminState {
    pub fn new(
        core: InternalState,
        identity: GatewayIdentity,
        directory: Directory,
        hands: Hands,
        files: Files,
        snapshots: Snapshots,
        telemetry: crate::frontend_telemetry::Telemetry,
    ) -> Self {
        Self {
            core,
            identity,
            directory,
            hands,
            files,
            snapshots,
            telemetry,
            owners: None,
            settings_lock: Arc::new(Mutex::new(())),
            coverage_wake: Arc::new(tokio::sync::Notify::new()),
            verify_slots: Arc::new(Semaphore::new(4)),
            verify_attempts: Arc::new(Mutex::new(HashMap::new())),
        }
    }
    pub fn with_owners(mut self, owners: OwnerClients) -> Self {
        self.owners = Some(owners);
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
            500 => "internal_error",
            504 => "timeout",
            _ => "http_error",
        };
        (self.0,Json(json!({"error":{"version":1,"code":code,"message":self.1,"status":self.0.as_u16()}}))).into_response()
    }
}
impl From<OwnerError> for ApiError {
    fn from(error: OwnerError) -> Self {
        match error {
            OwnerError::Invalid => Self::validation("invalid owner policy"),
            OwnerError::Conflict => Self::conflict("owner policy revision changed; reload"),
            OwnerError::Unavailable => Self::not_found("owner account unavailable"),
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
impl From<AuditError> for ApiError {
    fn from(e: AuditError) -> Self {
        match e {
            AuditError::Invalid => Self::bad("invalid audit request"),
            _ => Self::unavailable(),
        }
    }
}
impl From<ProviderError> for ApiError {
    fn from(e: ProviderError) -> Self {
        match e {
            ProviderError::Unavailable => Self::unavailable(),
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
async fn admission(State(s): State<AdminState>, mut req: Request, next: Next) -> Response {
    let verification = if req.method() == Method::GET || req.method() == Method::HEAD {
        s.identity.request_principal(req.headers()).await
    } else {
        s.identity.require_mutation(req.headers()).await
    };
    let principal = match verification {
        Ok(p) => p,
        Err(e) => return identity_error(e),
    };
    // Availability is not authority: verify the caller before probing providers.
    let section = req
        .uri()
        .path()
        .strip_prefix("/admin/api/")
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("");
    if (section == "skills" || section == "appium")
        && !crate::identity::bearer(req.headers())
            .is_ok_and(|token| token.starts_with("briareus-session."))
    {
        return identity_error(IdentityError::Denied);
    }
    let provider = match section {
        "files" | "terminal" => Some("server"),
        "browser" => Some("playwright"),
        "appium" => Some("appium"),
        "analysis" => Some("ghidra"),
        _ => None,
    };
    if let Some(id) = provider
        && !s.directory.connected(id).await
    {
        return ApiError::unavailable().into_response();
    }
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
        .route("/admin/api/dashboard", get(dashboard))
        .route("/admin/api/dashboard/workspace", get(workspace_dashboard))
        .route("/admin/api/accounts", get(accounts).post(create_account))
        .route(
            "/admin/api/accounts/{provider}/{account_id}",
            put(update_account).delete(delete_account),
        )
        .route(
            "/admin/api/accounts/verify-candidate",
            post(verify_candidate),
        )
        .route(
            "/admin/api/accounts/{provider}/{account_id}/verify",
            post(verify_account),
        )
        .route("/admin/api/calls", get(calls).delete(clear_calls))
        .route("/admin/api/calls/gateway", get(gateway_calls))
        .route("/admin/api/calls/gateway/recent", get(gateway_recent_calls))
        .route("/admin/api/calls/{id}", delete(delete_call))
        .route("/admin/api/calls/stream", get(calls_stream))
        .route("/admin/api/files", get(file_list).delete(file_delete))
        .route(
            "/admin/api/files/upload",
            post(file_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/admin/api/files/mkdir", post(file_mkdir))
        .route("/admin/api/files/download", get(file_download))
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
async fn account_list(
    s: &AdminState,
    provider: Option<Provider>,
) -> Result<crate::accounts::AccountList, ApiError> {
    if let Some(owners) = &s.owners {
        return Ok(owners.list(provider).await?);
    }
    Ok(s.core.accounts.list(provider).await?)
}

pub async fn dashboard_value(s: &AdminState) -> Result<Value, ApiError> {
    let (accounts, calls, workspace, analysis) = tokio::try_join!(
        account_list(s, None),
        async { Ok::<_, ApiError>(s.core.audit.summary().await?) },
        async { Ok::<_, ApiError>(s.snapshots.view(WORKSPACE).await?) },
        async { Ok::<_, ApiError>(s.snapshots.view(OVERVIEW).await?) },
    )?;
    let enabled = accounts.accounts.iter().filter(|a| a.enabled).count();
    let mut by_provider = serde_json::Map::new();
    for p in Provider::ALL {
        let key = serde_json::to_value(p)
            .map_err(|_| ApiError::unavailable())?
            .as_str()
            .ok_or_else(ApiError::unavailable)?
            .to_owned();
        by_provider.insert(
            key,
            json!(
                accounts
                    .accounts
                    .iter()
                    .filter(|a| a.enabled && a.provider == p)
                    .count()
            ),
        );
    }
    Ok(
        json!({"accounts":{"total":accounts.count,"enabled":enabled,"by_provider":by_provider},"calls":calls,"workspace":workspace.0,"workspace_meta":workspace.1,"analysis":analysis_summary(analysis.0),"analysis_meta":analysis.1}),
    )
}
async fn workspace_dashboard(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let (workspace, workspace_meta) = s.snapshots.view(WORKSPACE).await?;
    Ok(Json(
        json!({"workspace":workspace,"workspace_meta":workspace_meta}),
    ))
}
async fn dashboard(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(dashboard_value(&s).await?))
}
#[derive(Deserialize)]
struct ProviderQuery {
    provider: Option<Provider>,
}
async fn accounts(
    State(s): State<AdminState>,
    Query(q): Query<ProviderQuery>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(account_list(&s, q.provider).await?))
}
async fn create_account(
    State(s): State<AdminState>,
    Input(p): Input<AccountPayload>,
) -> Result<impl IntoResponse, ApiError> {
    let a = if let Some(owners) = &s.owners {
        let provider = p.provider;
        let change = owner_mutation(p, None)?;
        owner_public_to_panel(owners.provider(provider).upsert(&change).await?)
            .map_err(|_| ApiError::unavailable())?
    } else {
        s.core.accounts.create(p).await?
    };
    s.publish("management.events", "account.created", json!(a))
        .await;
    Ok((StatusCode::CREATED, Json(a)))
}
#[derive(Deserialize)]
struct AccountUpdate {
    #[serde(flatten)]
    account: AccountPayload,
    expected_updated_at: Option<String>,
}
fn parse_timestamp(v: &str) -> Result<NaiveDateTime, ApiError> {
    if let Ok(t) = DateTime::parse_from_rfc3339(v) {
        return Ok(t.naive_utc());
    }
    v.parse().map_err(|_| ApiError::bad("invalid timestamp"))
}
async fn update_account(
    State(s): State<AdminState>,
    Path((provider, id)): Path<(Provider, String)>,
    Input(p): Input<AccountUpdate>,
) -> Result<impl IntoResponse, ApiError> {
    let expected = p
        .expected_updated_at
        .as_deref()
        .map(parse_timestamp)
        .transpose()?;
    let a = if let Some(owners) = &s.owners {
        let client = owners.provider(provider);
        let matches: Vec<_> = client
            .list()
            .await?
            .into_iter()
            .filter(|a| a.id == id || a.alias == id)
            .collect();
        let old = match matches.as_slice() {
            [one] => one,
            [] => return Err(ApiError::not_found("account not found")),
            _ => return Err(ApiError::conflict("ambiguous account selector")),
        };
        if expected.is_some_and(|e| parse_timestamp(&old.updated_at).ok() != Some(e)) {
            return Err(ApiError::conflict(
                "account changed since it was loaded; reload",
            ));
        }
        let change = owner_mutation(p.account, Some(old))?;
        owner_public_to_panel(client.upsert(&change).await?).map_err(|_| ApiError::unavailable())?
    } else {
        s.core
            .accounts
            .update(provider, &id, p.account, expected)
            .await?
    };
    s.publish("management.events", "account.updated", json!(a))
        .await;
    Ok(Json(a))
}
async fn delete_account(
    State(s): State<AdminState>,
    Path((provider, id)): Path<(Provider, String)>,
) -> Result<Json<Value>, ApiError> {
    let actual = if let Some(owners) = &s.owners {
        let client = owners.provider(provider);
        let matches: Vec<_> = client
            .list()
            .await?
            .into_iter()
            .filter(|a| a.id == id || a.alias == id)
            .collect();
        let old = match matches.as_slice() {
            [one] => one,
            [] => return Err(ApiError::not_found("account not found")),
            _ => return Err(ApiError::conflict("ambiguous account selector")),
        };
        client.revoke(&old.id, old.revision).await?.id
    } else {
        s.core.accounts.delete(provider, &id).await?
    };
    s.publish(
        "management.events",
        "account.deleted",
        json!({"id":actual,"provider":provider}),
    )
    .await;
    Ok(Json(json!({"deleted":true,"id":id,"provider":provider})))
}
#[derive(Deserialize)]
struct Candidate {
    #[serde(flatten)]
    account: AccountPayload,
    #[serde(default)]
    account_id: String,
    draft_revision: String,
}
// Provider authentication failures are not Control Panel session failures.
// Keep upstream HTTP status as evidence inside the structured error; returning
// a bare 401 would incorrectly invalidate the browser's authenticated session.
#[derive(Debug)]
enum VerificationFailure {
    Admin(ApiError),
    Provider(provider_verify::VerifyError),
}
impl From<ApiError> for VerificationFailure {
    fn from(error: ApiError) -> Self {
        Self::Admin(error)
    }
}
impl From<AccountError> for VerificationFailure {
    fn from(error: AccountError) -> Self {
        Self::Admin(error.into())
    }
}
impl From<provider_verify::VerifyError> for VerificationFailure {
    fn from(error: provider_verify::VerifyError) -> Self {
        Self::Provider(error)
    }
}
impl IntoResponse for VerificationFailure {
    fn into_response(self) -> Response {
        use provider_verify::VerifyErrorKind as Kind;
        match self {
            Self::Admin(error) => error.into_response(),
            Self::Provider(error) => {
                let status = match error.kind {
                    Kind::Timeout => StatusCode::GATEWAY_TIMEOUT,
                    Kind::InvalidCa
                    | Kind::InvalidAppId
                    | Kind::InvalidPrivateKey
                    | Kind::ClientConfiguration => StatusCode::UNPROCESSABLE_ENTITY,
                    _ => StatusCode::BAD_GATEWAY,
                };
                let mut detail = json!({"version":1,"code":error.kind.code(),"message":error.to_string(),"status":status.as_u16()});
                if let Some(upstream) = error.provider_status {
                    detail["provider_status"] = json!(upstream);
                }
                (status, Json(json!({"error":detail}))).into_response()
            }
        }
    }
}
async fn bounded_account_verification(
    s: &AdminState,
    account: &crate::accounts::ResolvedAccount,
) -> Result<Value, VerificationFailure> {
    tokio::time::timeout(Duration::from_secs(20), async {
        let _slot = s
            .verify_slots
            .acquire()
            .await
            .map_err(|_| ApiError::unavailable())?;
        let verified = provider_verify::verify(account).await?;
        if verified["ok"] != true {
            return Err(provider_verify::VerifyError::from(
                provider_verify::VerifyErrorKind::InvalidResponse,
            )
            .into());
        }
        Ok(verified)
    })
    .await
    .map_err(|_| provider_verify::VerifyError::from(provider_verify::VerifyErrorKind::Timeout))?
}
async fn verify_candidate(
    State(s): State<AdminState>,
    Extension(p): Extension<Principal>,
    Input(input): Input<Candidate>,
) -> Result<Json<Value>, VerificationFailure> {
    if input.draft_revision.is_empty()
        || input.draft_revision.len() > 128
        || input.account_id.len() > 36
        || input.account.credential.len() > 131072
    {
        return Err(ApiError::bad("invalid candidate request").into());
    }
    {
        let now = Instant::now();
        let mut map = s.verify_attempts.lock().await;
        map.retain(|_, v| {
            v.back()
                .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60))
        });
        if map.len() >= 4096 && !map.contains_key(&p.subject) {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "candidate verification rate limit exceeded".into(),
            )
            .into());
        }
        let bucket = map.entry(p.subject.clone()).or_default();
        while bucket
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            bucket.pop_front();
        }
        if bucket.len() >= 20 {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "candidate verification rate limit exceeded".into(),
            )
            .into());
        }
        bucket.push_back(now);
    }
    let provider = input.account.provider;
    let verification = if let Some(owners) = &s.owners {
        let client = owners.provider(provider);
        let selected = if input.account_id.is_empty() {
            None
        } else {
            let matches: Vec<_> = client
                .list()
                .await
                .map_err(ApiError::from)?
                .into_iter()
                .filter(|a| a.id == input.account_id || a.alias == input.account_id)
                .collect();
            match matches.as_slice() {
                [one] => Some(one.clone()),
                [] => return Err(ApiError::not_found("account not found").into()),
                _ => return Err(ApiError::conflict("ambiguous account selector").into()),
            }
        };
        let supplied_credential = !input.account.credential.trim().is_empty();
        let change = owner_mutation(input.account, selected.as_ref())?;
        if supplied_credential {
            let account =
                owner_public_to_panel(change.public).map_err(|_| ApiError::unavailable())?;
            let credential = change
                .credential
                .ok_or_else(|| ApiError::validation("credential required"))?;
            let candidate = crate::accounts::ResolvedAccount {
                account,
                credential,
            };
            bounded_account_verification(&s, &candidate).await?
        } else {
            let old = selected
                .ok_or_else(|| ApiError::validation("credential required for new account"))?;
            if !old.enabled
                || change.public.auth_type != old.auth_type
                || change.public.base_url != old.base_url
                || change.public.external_id != old.external_id
                || change.public.verify_tls != old.verify_tls
                || change.public.ca_cert_pem != old.ca_cert_pem
            {
                return Err(ApiError::validation(
                    "new credential required when authentication changes",
                )
                .into());
            }
            client
                .verify_account(&old.id)
                .await
                .map_err(ApiError::from)?
        }
    } else {
        let candidate = s
            .core
            .accounts
            .candidate(input.account, &input.account_id)
            .await?;
        bounded_account_verification(&s, &candidate).await?
    };
    let mut result = json!({"ok":true,"provider":provider,"draft_revision":input.draft_revision});
    if provider.supports_commit_identity() {
        result["default_commit_identity"] = verification["default_commit_identity"].clone();
    }
    Ok(Json(result))
}
async fn verify_account(
    State(s): State<AdminState>,
    Path((provider, id)): Path<(Provider, String)>,
) -> Result<Json<Value>, VerificationFailure> {
    let (actual, result) = if let Some(owners) = &s.owners {
        let client = owners.provider(provider);
        let matches: Vec<_> = client
            .list()
            .await
            .map_err(ApiError::from)?
            .into_iter()
            .filter(|a| a.id == id || a.alias == id)
            .collect();
        let stored = match matches.as_slice() {
            [one] if one.enabled => one,
            [] => return Err(ApiError::not_found("account not found").into()),
            [_] => return Err(ApiError::not_found("account disabled").into()),
            _ => return Err(ApiError::conflict("ambiguous account selector").into()),
        };
        let verified = client
            .verify_account(&stored.id)
            .await
            .map_err(ApiError::from)?;
        (stored.id.clone(), verified)
    } else {
        let a = s.core.accounts.resolve(provider, &id).await?;
        let verified = bounded_account_verification(&s, &a).await?;
        (a.account.id, verified)
    };
    s.publish(
        "management.events",
        "account.verified",
        json!({"id":actual,"provider":provider,"ok":true}),
    )
    .await;
    Ok(Json(result))
}
fn default_limit() -> i64 {
    100
}
#[derive(Deserialize)]
struct CallsQuery {
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    module: String,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    account_id: String,
    status: Option<Status>,
    #[serde(default)]
    search: String,
}
async fn calls(
    State(s): State<AdminState>,
    Query(q): Query<CallsQuery>,
) -> Result<Json<Value>, ApiError> {
    let cursor = if q.cursor.is_empty() {
        None
    } else {
        if q.cursor.len() > 512 {
            return Err(ApiError::bad("invalid calls cursor"));
        }
        let data = URL_SAFE_NO_PAD
            .decode(q.cursor.trim_end_matches('='))
            .map_err(|_| ApiError::bad("invalid calls cursor"))?;
        let (at, id): (String, String) =
            serde_json::from_slice(&data).map_err(|_| ApiError::bad("invalid calls cursor"))?;
        Some((parse_timestamp(&at)?, id))
    };
    let page = s
        .core
        .audit
        .query(Filter {
            limit: q.limit,
            offset: q.offset,
            cursor,
            module: q.module.trim().into(),
            tool: q.tool.trim().into(),
            provider: q.provider.trim().into(),
            account_id: q.account_id.trim().into(),
            status: q.status,
            search: q.search.trim().into(),
        })
        .await?;
    let next = page
        .next_cursor_at
        .map(|at| {
            URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&(
                    at.to_rfc3339_opts(SecondsFormat::AutoSi, false),
                    page.next_cursor_id,
                ))
                .unwrap_or_default(),
            )
        })
        .unwrap_or_default();
    Ok(Json(
        json!({"events":page.events,"count":page.count,"total":page.total,"limit":q.limit,"offset":q.offset,"has_more":page.has_more,"next_cursor":next}),
    ))
}
#[derive(Deserialize)]
struct GatewayCallsQuery {
    #[serde(default)]
    cursor: u64,
    #[serde(default = "gateway_call_bytes")]
    max_bytes: usize,
}
fn gateway_call_bytes() -> usize {
    16384
}
async fn gateway_calls(
    State(s): State<AdminState>,
    Query(q): Query<GatewayCallsQuery>,
) -> Result<Json<Value>, ApiError> {
    if !(2048..=65536).contains(&q.max_bytes) {
        return Err(ApiError::bad("invalid Gateway audit page size"));
    }
    Ok(Json(
        s.identity
            .audit_page(q.cursor, q.max_bytes)
            .await
            .map_err(|_| ApiError::unavailable())?,
    ))
}
#[derive(Deserialize)]
struct GatewayRecentQuery {
    #[serde(default)]
    before: Option<u64>,
    #[serde(default = "gateway_recent_limit")]
    limit: usize,
}
fn gateway_recent_limit() -> usize {
    100
}
async fn gateway_recent_calls(
    State(s): State<AdminState>,
    Query(q): Query<GatewayRecentQuery>,
) -> Result<Json<Value>, ApiError> {
    if !(1..=100).contains(&q.limit) {
        return Err(ApiError::bad("invalid Gateway recent limit"));
    }
    Ok(Json(
        s.identity
            .audit_recent(q.before, q.limit)
            .await
            .map_err(|_| ApiError::unavailable())?,
    ))
}

async fn clear_calls(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let result = json!({"deleted":s.core.audit.clear().await?});
    s.publish("management.events", "calls.cleared", result.clone())
        .await;
    s.publish("mcp.calls", "calls.cleared", result.clone())
        .await;
    Ok(Json(result))
}
async fn delete_call(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if !s.core.audit.delete(&id).await? {
        return Err(ApiError::not_found("call not found"));
    }
    let result = json!({"id":id,"deleted":true});
    s.publish("management.events", "calls.deleted", result.clone())
        .await;
    s.publish("mcp.calls", "calls.deleted", result.clone())
        .await;
    Ok(Json(result))
}
async fn calls_stream(
    State(s): State<AdminState>,
    Extension(p): Extension<Principal>,
) -> impl IntoResponse {
    let stream = async_stream::stream! {
        let mut seen=HashSet::new();
        while p.is_active(){
            let Ok(latest)=s.core.audit.recent(100).await else{break;};
            for item in latest.events.iter().rev(){
                if !p.is_active(){return;}
                if seen.insert(item.id.clone()) && let Ok(event)=SseEvent::default().json_data(item){yield Ok::<_,Infallible>(event);}
            }
            if seen.len()>5000{seen=latest.events.into_iter().map(|v|v.id).collect();}
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(1))
            .text("keepalive"),
    )
}
fn file_limit() -> usize {
    500
}
#[derive(Deserialize)]
struct FileQuery {
    #[serde(default)]
    path: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "file_limit")]
    limit: usize,
}
async fn file_list(
    State(s): State<AdminState>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Value>, ApiError> {
    if !(1..=1000).contains(&q.limit) {
        return Err(ApiError::bad("invalid listing limit"));
    }
    let files = s.files.clone();
    let current = q.path.trim().trim_matches('/').to_owned();
    let parent = std::path::Path::new(&current)
        .parent()
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path = q.path.clone();
    let listing = tokio::task::spawn_blocking(move || files.list(&path, q.offset, q.limit))
        .await
        .map_err(|_| ApiError::unavailable())??;
    let (stats, meta) = s.snapshots.view(WORKSPACE).await?;
    Ok(Json(
        json!({"listing":listing,"current_path":current,"parent_path":parent,"stats":stats,"stats_meta":meta}),
    ))
}
#[derive(Deserialize)]
struct DeleteFile {
    path: String,
    #[serde(default)]
    recursive: bool,
}
async fn file_delete(
    State(s): State<AdminState>,
    Query(q): Query<DeleteFile>,
) -> Result<Json<Value>, ApiError> {
    let f = s.files.clone();
    let result = tokio::task::spawn_blocking(move || f.delete(&q.path, q.recursive))
        .await
        .map_err(|_| ApiError::unavailable())??;
    s.publish("management.events", "files.deleted", result.clone())
        .await;
    Ok(Json(result))
}
#[derive(Deserialize)]
struct DownloadFile {
    path: String,
}
async fn file_download(
    State(s): State<AdminState>,
    Query(q): Query<DownloadFile>,
) -> Result<Response, ApiError> {
    let f = s.files.clone();
    let (entry, file) = tokio::task::spawn_blocking(move || f.download(&q.path))
        .await
        .map_err(|_| ApiError::unavailable())??;
    let mut response = Response::new(Body::from_stream(tokio_util::io::ReaderStream::new(
        tokio::fs::File::from_std(file),
    )));
    let disposition = format!(
        "attachment; filename*=UTF-8''{}",
        url::form_urlencoded::byte_serialize(entry.name.as_bytes())
            .collect::<String>()
            .replace('+', "%20")
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(|_| ApiError::bad("invalid filename"))?,
    );
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(if entry.mime_type.is_empty() {
            "application/octet-stream"
        } else {
            &entry.mime_type
        })
        .map_err(|_| ApiError::bad("invalid media type"))?,
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&entry.size_bytes.to_string())
            .map_err(|_| ApiError::unavailable())?,
    );
    Ok(response)
}
async fn file_mkdir(
    State(s): State<AdminState>,
    mut form: Multipart,
) -> Result<Json<Value>, ApiError> {
    let (mut path, mut name) = (String::new(), String::new());
    while let Some(field) = form
        .next_field()
        .await
        .map_err(|_| ApiError::bad("invalid form"))?
    {
        match field.name() {
            Some("path") => {
                path = field
                    .text()
                    .await
                    .map_err(|_| ApiError::bad("invalid path"))?
            }
            Some("name") => {
                name = field
                    .text()
                    .await
                    .map_err(|_| ApiError::bad("invalid name"))?
            }
            _ => return Err(ApiError::bad("unknown form field")),
        }
    }
    let name = name.trim().trim_matches('/');
    if name.is_empty() || name.contains(['/', '\\']) || matches!(name, "." | "..") {
        return Err(ApiError::bad("a single directory name is required"));
    }
    let destination = format!("{}/{}", path.trim().trim_matches('/'), name);
    let f = s.files.clone();
    let entry = tokio::task::spawn_blocking(move || f.mkdir(&destination))
        .await
        .map_err(|_| ApiError::unavailable())??;
    let result = json!(entry);
    s.publish(
        "management.events",
        "files.directory_created",
        result.clone(),
    )
    .await;
    Ok(Json(result))
}
async fn bounded_field(mut field: axum::extract::multipart::Field<'_>) -> Result<String, ApiError> {
    let mut data = Vec::new();
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|_| ApiError::bad("invalid multipart field"))?
    {
        if data.len() + chunk.len() > 8192 {
            return Err(ApiError::bad("multipart field too large"));
        }
        data.extend_from_slice(&chunk);
    }
    String::from_utf8(data).map_err(|_| ApiError::bad("invalid multipart text"))
}
async fn file_upload(
    State(s): State<AdminState>,
    mut form: Multipart,
) -> Result<Json<Value>, ApiError> {
    let mut staged = None;
    let mut path = String::new();
    let mut filename = String::new();
    let mut overwrite = false;
    while let Some(mut field) = form
        .next_field()
        .await
        .map_err(|_| ApiError::bad("invalid upload"))?
    {
        match field.name() {
            Some("path") => path = bounded_field(field).await?,
            Some("overwrite") => {
                overwrite = match bounded_field(field).await?.as_str() {
                    "true" | "1" | "on" => true,
                    "false" | "0" | "off" => false,
                    _ => return Err(ApiError::bad("invalid overwrite")),
                }
            }
            Some("file") if staged.is_none() => {
                filename = std::path::Path::new(field.file_name().unwrap_or("upload.bin"))
                    .file_name()
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| ApiError::bad("invalid filename"))?
                    .to_owned();
                if filename.contains(['/', '\\']) || matches!(filename.as_str(), "." | "..") {
                    return Err(ApiError::bad("invalid filename"));
                }
                let mut temp = s.files.stage()?;
                let mut file =
                    tokio::fs::File::from_std(temp.file.take().ok_or_else(ApiError::unavailable)?);
                let mut size = 0u64;
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|_| ApiError::bad("invalid upload chunk"))?
                {
                    size = size
                        .checked_add(chunk.len() as u64)
                        .ok_or(FileError::Limit)?;
                    if size > s.files.max_upload {
                        return Err(FileError::Limit.into());
                    }
                    file.write_all(&chunk).await.map_err(|_| FileError::Io)?;
                }
                file.sync_all().await.map_err(|_| FileError::Io)?;
                drop(file);
                staged = Some(temp);
            }
            _ => return Err(ApiError::bad("unexpected multipart field")),
        }
    }
    let temp = staged.ok_or_else(|| ApiError::bad("file is required"))?;
    let destination = format!("{}/{}", path.trim().trim_matches('/'), filename);
    let f = s.files.clone();
    let entry = tokio::task::spawn_blocking(move || f.publish(&temp, &destination, overwrite))
        .await
        .map_err(|_| ApiError::unavailable())??;
    let result = json!(entry);
    s.publish("management.events", "files.uploaded", result.clone())
        .await;
    Ok(Json(result))
}
