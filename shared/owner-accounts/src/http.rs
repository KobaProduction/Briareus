//! Owner-local private management transport. These routes must only be
//! mounted on a Hand's existing private listener; never on Gateway public MCP.
//! The Panel is an authenticated administrative client, not the authority for
//! per-invocation credential resolution.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::{
    AccountMutation, AccountPublic, GitRuntimePolicy, ImportAccount, OwnerError, OwnerStore,
    SignozRuntimePolicy,
};

/// Private, service-authenticated owner route family.
pub const OWNER_ACCOUNTS_PATH: &str = "/internal/owner-accounts/v1";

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
pub struct OwnershipStatus {
    pub active: bool,
    pub generation: i64,
}

/// Mount ONLY on the Hand's private listener and network. Canonical Host and
/// private service-token checks are enforced at this route boundary. An ordinary public OAuth bearer is not
/// accepted. Never expose raw provider credentials in handler responses.
pub fn owner_accounts_router(store: OwnerStore, service_token: &str) -> Result<Router, OwnerError> {
    if service_token.is_empty()
        || service_token.len() > 4096
        || service_token != service_token.trim()
    {
        return Err(OwnerError::Invalid);
    }
    let expected = Admission {
        bearer: Arc::new(Zeroizing::new(format!("Bearer {service_token}"))),
        host: HeaderValue::from_str(&format!("{}:8000", store.owner().private_host()))
            .map_err(|_| OwnerError::Invalid)?,
    };
    Ok(Router::new()
        .route(&format!("{OWNER_ACCOUNTS_PATH}/state"), get(state))
        .route(&format!("{OWNER_ACCOUNTS_PATH}/manifest"), get(manifest))
        .route(&format!("{OWNER_ACCOUNTS_PATH}/stage"), post(stage))
        .route(&format!("{OWNER_ACCOUNTS_PATH}/activate"), post(activate))
        .route(&format!("{OWNER_ACCOUNTS_PATH}/accounts"), get(accounts))
        .route(
            &format!("{OWNER_ACCOUNTS_PATH}/git-policy"),
            get(git_policy).put(update_git_policy),
        )
        .route(
            &format!("{OWNER_ACCOUNTS_PATH}/signoz-policy"),
            get(signoz_policy).put(update_signoz_policy),
        )
        .route(
            &format!("{OWNER_ACCOUNTS_PATH}/accounts/{{id}}"),
            axum::routing::put(upsert),
        )
        .route(
            &format!("{OWNER_ACCOUNTS_PATH}/accounts/{{id}}/revoke"),
            post(revoke),
        )
        .route(
            &format!("{OWNER_ACCOUNTS_PATH}/accounts/{{id}}/verify"),
            post(verify_account),
        )
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(middleware::from_fn_with_state(expected, authorize))
        .with_state(store))
}

#[derive(Clone)]
struct Admission {
    bearer: Arc<Zeroizing<String>>,
    host: HeaderValue,
}

async fn authorize(State(expected): State<Admission>, request: Request, next: Next) -> Response {
    let mut values = request.headers().get_all(header::AUTHORIZATION).iter();
    let allowed = values.next().is_some_and(|h| {
        let v = h.as_bytes();
        v.len() == expected.bearer.len() && bool::from(v.ct_eq(expected.bearer.as_bytes()))
    }) && values.next().is_none();
    // The shared MCP runtime's Host admission applies only to /mcp. Owner
    // management paths must enforce their own exact private Host boundary.
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let host_ok = hosts.next().is_some_and(|h| h == expected.host) && hosts.next().is_none();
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

impl IntoResponse for OwnerError {
    fn into_response(self) -> Response {
        // No provider URL, credential metadata, plaintext, ciphertext or SQL
        // details enter administrative HTTP error bodies.
        let (code, message) = match self {
            Self::Invalid => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid owner account request",
            ),
            Self::NotActive => (
                StatusCode::SERVICE_UNAVAILABLE,
                "owner accounts not activated",
            ),
            Self::Unavailable => (StatusCode::NOT_FOUND, "account unavailable"),
            Self::Conflict => (StatusCode::CONFLICT, "owner account revision conflict"),
            Self::Storage | Self::Credential => (
                StatusCode::SERVICE_UNAVAILABLE,
                "owner accounts unavailable",
            ),
        };
        (code, Json(serde_json::json!({"message":message}))).into_response()
    }
}

async fn state(State(store): State<OwnerStore>) -> Result<Json<OwnershipStatus>, OwnerError> {
    let (active, generation) = store.ownership_state().await?;
    Ok(Json(OwnershipStatus { active, generation }))
}
async fn manifest(State(store): State<OwnerStore>) -> Result<Json<Manifest>, OwnerError> {
    let (count, digest) = store.manifest().await?;
    Ok(Json(Manifest { count, digest }))
}
async fn git_policy(State(store): State<OwnerStore>) -> Result<Json<GitRuntimePolicy>, OwnerError> {
    Ok(Json(store.git_policy().await?))
}
async fn update_git_policy(
    State(store): State<OwnerStore>,
    Json(input): Json<GitPolicyUpdate>,
) -> Result<Json<GitRuntimePolicy>, OwnerError> {
    Ok(Json(
        store
            .update_git_policy(input.expected_revision, input.policy)
            .await?,
    ))
}
async fn signoz_policy(
    State(store): State<OwnerStore>,
) -> Result<Json<SignozRuntimePolicy>, OwnerError> {
    Ok(Json(store.signoz_policy().await?))
}
async fn update_signoz_policy(
    State(store): State<OwnerStore>,
    Json(input): Json<SignozPolicyUpdate>,
) -> Result<Json<SignozRuntimePolicy>, OwnerError> {
    Ok(Json(
        store
            .update_signoz_policy(input.expected_revision, input.policy)
            .await?,
    ))
}
async fn stage(
    State(store): State<OwnerStore>,
    Json(input): Json<ImportAccount>,
) -> Result<StatusCode, OwnerError> {
    store.stage(input).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn activate(
    State(store): State<OwnerStore>,
    Json(request): Json<Manifest>,
) -> Result<StatusCode, OwnerError> {
    store.activate(request.count, &request.digest).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn accounts(State(store): State<OwnerStore>) -> Result<Json<Vec<AccountPublic>>, OwnerError> {
    Ok(Json(store.list().await?))
}
async fn upsert(
    State(store): State<OwnerStore>,
    Path(id): Path<String>,
    Json(input): Json<AccountMutation>,
) -> Result<Json<AccountPublic>, OwnerError> {
    if id != input.public.id {
        return Err(OwnerError::Invalid);
    }
    Ok(Json(store.upsert(input).await?))
}
async fn verify_account(
    State(store): State<OwnerStore>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, OwnerError> {
    Ok(Json(store.verify_account(&id).await?))
}
async fn revoke(
    State(store): State<OwnerStore>,
    Path(id): Path<String>,
    Json(request): Json<Revoke>,
) -> Result<Json<AccountPublic>, OwnerError> {
    Ok(Json(store.revoke(&id, request.expected_revision).await?))
}
