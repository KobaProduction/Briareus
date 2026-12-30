//! ProviderHand-local private management transport. These routes must only be
//! mounted on a Hand's existing private listener; never on Gateway public MCP.
//! The Panel is an authenticated administrative client, not the authority for
//! per-invocation credential resolution.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::{
    AccountMutation, AccountPublic, GitRuntimePolicy, ImportAccount, ProviderAccountError,
    ProviderAccountStore, SignozRuntimePolicy,
};

/// Private, service-authenticated provider-account administration routes.
pub const PROVIDER_ACCOUNT_ADMIN_PATH: &str = "/internal/owner-accounts/v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub count: usize,
    pub digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revoke {
    pub expected_revision: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitPolicyUpdate {
    expected_revision: i64,
    policy: GitRuntimePolicy,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignozPolicyUpdate {
    expected_revision: i32,
    policy: SignozRuntimePolicy,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAccountActivationStatus {
    pub active: bool,
    pub generation: i64,
}

/// Route composition shares one private owner state and admission.
fn ownership_routes() -> Router<ProviderAccountStore> {
    Router::new()
        .route(&format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/state"), get(state))
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/manifest"),
            get(manifest),
        )
        .route(&format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/stage"), post(stage))
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/activate"),
            post(activate),
        )
}

fn policy_routes() -> Router<ProviderAccountStore> {
    Router::new()
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/git-policy"),
            get(git_policy).put(update_git_policy),
        )
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/signoz-policy"),
            get(signoz_policy).put(update_signoz_policy),
        )
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/verify-candidate"),
            post(verify_candidate),
        )
}

fn account_routes() -> Router<ProviderAccountStore> {
    Router::new()
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/accounts"),
            get(accounts),
        )
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/accounts/{{id}}"),
            axum::routing::put(upsert),
        )
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/accounts/{{id}}/revoke"),
            post(revoke),
        )
        .route(
            &format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/accounts/{{id}}/verify"),
            post(verify_account),
        )
}

fn private_admission(
    store: &ProviderAccountStore,
    token: &str,
) -> Result<Admission, ProviderAccountError> {
    if token.is_empty() || token.len() > 4096 || token != token.trim() {
        return Err(ProviderAccountError::Invalid);
    }
    Ok(Admission {
        bearer: Arc::new(Zeroizing::new(format!("Bearer {token}"))),
        host: HeaderValue::from_str(&format!("{}:8000", store.provider_hand().private_host()))
            .map_err(|_| ProviderAccountError::Invalid)?,
    })
}

/// Mount ONLY on the Hand's private listener and network. Canonical Host and
/// service token are enforced at this boundary, never public OAuth authority.
pub fn provider_accounts_router(
    store: ProviderAccountStore,
    service_token: &str,
) -> Result<Router, ProviderAccountError> {
    provider_accounts_router_with_routes(store, service_token, Router::new())
}

/// The Hand supplies its private routes before the shared authorization layers are installed.
pub fn provider_accounts_router_with_routes(
    store: ProviderAccountStore,
    service_token: &str,
    routes: Router<ProviderAccountStore>,
) -> Result<Router, ProviderAccountError> {
    let expected = private_admission(&store, service_token)?;
    Ok(ownership_routes()
        .merge(policy_routes())
        .merge(account_routes())
        .merge(routes)
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(middleware::from_fn_with_state(expected, authorize))
        .with_state(store))
}

#[derive(Clone)]
struct Admission {
    bearer: Arc<Zeroizing<String>>,
    host: HeaderValue,
}

fn valid_private_bearer(headers: &HeaderMap, expected: &Admission) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    values.next().is_some_and(|header| {
        let bytes = header.as_bytes();
        bytes.len() == expected.bearer.len() && bool::from(bytes.ct_eq(expected.bearer.as_bytes()))
    }) && values.next().is_none()
}

fn valid_private_host(headers: &HeaderMap, expected: &Admission) -> bool {
    let mut values = headers.get_all(header::HOST).iter();
    values.next().is_some_and(|header| header == expected.host) && values.next().is_none()
}

async fn authorize(State(expected): State<Admission>, request: Request, next: Next) -> Response {
    let allowed = valid_private_bearer(request.headers(), &expected);
    // Private Host admission is independent of the public MCP Host check.
    let host_ok = valid_private_host(request.headers(), &expected);
    let mut response = if !allowed {
        StatusCode::UNAUTHORIZED.into_response()
    } else if !host_ok {
        StatusCode::FORBIDDEN.into_response()
    } else {
        next.run(request).await
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    response
}

/// A deliberately safe, non-provider-specific administrative error projection.
fn public_error(error: ProviderAccountError) -> (StatusCode, &'static str) {
    match error {
        ProviderAccountError::Invalid => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid owner account request",
        ),
        ProviderAccountError::NotActive => (
            StatusCode::SERVICE_UNAVAILABLE,
            "owner accounts not activated",
        ),
        ProviderAccountError::Unavailable => (StatusCode::NOT_FOUND, "account unavailable"),
        ProviderAccountError::Conflict => (StatusCode::CONFLICT, "owner account revision conflict"),
        ProviderAccountError::Storage | ProviderAccountError::Credential => (
            StatusCode::SERVICE_UNAVAILABLE,
            "owner accounts unavailable",
        ),
    }
}
impl IntoResponse for ProviderAccountError {
    fn into_response(self) -> Response {
        // Never leak provider bodies, SQL details, credentials or ciphertext.
        let (status, message) = public_error(self);
        (status, Json(serde_json::json!({"message":message}))).into_response()
    }
}

async fn state(
    State(store): State<ProviderAccountStore>,
) -> Result<Json<ProviderAccountActivationStatus>, ProviderAccountError> {
    let (active, generation) = store.activation_state().await?;
    Ok(Json(ProviderAccountActivationStatus { active, generation }))
}
async fn manifest(
    State(store): State<ProviderAccountStore>,
) -> Result<Json<Manifest>, ProviderAccountError> {
    let (count, digest) = store.manifest().await?;
    Ok(Json(Manifest { count, digest }))
}
async fn git_policy(
    State(store): State<ProviderAccountStore>,
) -> Result<Json<GitRuntimePolicy>, ProviderAccountError> {
    Ok(Json(store.git_policy().await?))
}
async fn update_git_policy(
    State(store): State<ProviderAccountStore>,
    Json(input): Json<GitPolicyUpdate>,
) -> Result<Json<GitRuntimePolicy>, ProviderAccountError> {
    Ok(Json(
        store
            .update_git_policy(input.expected_revision, input.policy)
            .await?,
    ))
}
async fn signoz_policy(
    State(store): State<ProviderAccountStore>,
) -> Result<Json<SignozRuntimePolicy>, ProviderAccountError> {
    Ok(Json(store.signoz_policy().await?))
}
async fn update_signoz_policy(
    State(store): State<ProviderAccountStore>,
    Json(input): Json<SignozPolicyUpdate>,
) -> Result<Json<SignozRuntimePolicy>, ProviderAccountError> {
    Ok(Json(
        store
            .update_signoz_policy(input.expected_revision, input.policy)
            .await?,
    ))
}
async fn verify_candidate(
    State(store): State<ProviderAccountStore>,
    input: Result<Json<ImportAccount>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<serde_json::Value>, ProviderAccountError> {
    let Json(input) = input.map_err(|_| ProviderAccountError::Invalid)?;
    Ok(Json(store.verify_candidate(input).await?))
}

async fn stage(
    State(store): State<ProviderAccountStore>,
    Json(input): Json<ImportAccount>,
) -> Result<StatusCode, ProviderAccountError> {
    store.stage(input).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn activate(
    State(store): State<ProviderAccountStore>,
    Json(request): Json<Manifest>,
) -> Result<StatusCode, ProviderAccountError> {
    store.activate(request.count, &request.digest).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn accounts(
    State(store): State<ProviderAccountStore>,
) -> Result<Json<Vec<AccountPublic>>, ProviderAccountError> {
    Ok(Json(store.list().await?))
}
async fn upsert(
    State(store): State<ProviderAccountStore>,
    Path(id): Path<String>,
    Json(input): Json<AccountMutation>,
) -> Result<Json<AccountPublic>, ProviderAccountError> {
    if id != input.public.id {
        return Err(ProviderAccountError::Invalid);
    }
    Ok(Json(store.upsert(input).await?))
}
async fn verify_account(
    State(store): State<ProviderAccountStore>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ProviderAccountError> {
    Ok(Json(store.verify_account(&id).await?))
}
async fn revoke(
    State(store): State<ProviderAccountStore>,
    Path(id): Path<String>,
    Json(request): Json<Revoke>,
) -> Result<Json<AccountPublic>, ProviderAccountError> {
    Ok(Json(store.revoke(&id, request.expected_revision).await?))
}
