//! Account administration and provider-owner orchestration.
//! The Panel is an optional client; account mutations remain authoritative in each Hand.
use super::{AdminState, ApiError, Input};
use crate::{
    accounts::{AccountError, AccountPayload, Provider, provider_account_mutation},
    identity::Principal,
    provider_verify,
};
use axum::{
    Json, Router,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use briareus_provider_accounts::{ProviderAccountAdminClient, ProviderAccountError, ProviderHand};
use chrono::{DateTime, NaiveDateTime};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};

#[derive(Clone)]
pub struct ProviderAccountAdminClients {
    pub github: ProviderAccountAdminClient,
    pub gitlab: ProviderAccountAdminClient,
    pub coolify: ProviderAccountAdminClient,
    pub grafana: ProviderAccountAdminClient,
    pub signoz: ProviderAccountAdminClient,
}
impl ProviderAccountAdminClients {
    pub fn new(service_token: &str) -> Result<Self, ProviderAccountError> {
        Ok(Self {
            github: ProviderAccountAdminClient::new(ProviderHand::Github, service_token)?,
            gitlab: ProviderAccountAdminClient::new(ProviderHand::Gitlab, service_token)?,
            coolify: ProviderAccountAdminClient::new(ProviderHand::Coolify, service_token)?,
            grafana: ProviderAccountAdminClient::new(ProviderHand::Grafana, service_token)?,
            signoz: ProviderAccountAdminClient::new(ProviderHand::Signoz, service_token)?,
        })
    }

    pub fn provider(&self, provider: Provider) -> &ProviderAccountAdminClient {
        match provider {
            Provider::Github => &self.github,
            Provider::Gitlab => &self.gitlab,
            Provider::Coolify => &self.coolify,
            Provider::Grafana => &self.grafana,
            Provider::Signoz => &self.signoz,
        }
    }

    pub async fn selected(
        &self,
        provider: Provider,
        selector: &str,
    ) -> Result<briareus_provider_accounts::AccountPublic, ApiError> {
        let matches: Vec<_> = self
            .provider(provider)
            .list()
            .await?
            .into_iter()
            .filter(|a| a.id == selector || a.alias == selector)
            .collect();
        match matches.as_slice() {
            [one] => Ok(one.clone()),
            [] => Err(ApiError::not_found("account not found")),
            _ => Err(ApiError::conflict("ambiguous account selector")),
        }
    }

    pub async fn list(
        &self,
        provider: Option<Provider>,
    ) -> Result<crate::accounts::AccountList, ProviderAccountError> {
        let mut accounts = Vec::new();
        for p in Provider::ALL {
            if provider.is_none_or(|selected| selected == p) {
                for row in self.provider(p).list().await? {
                    accounts.push(row.try_into().map_err(|_| ProviderAccountError::Storage)?);
                }
            }
        }
        Ok(crate::accounts::AccountList {
            count: accounts.len(),
            accounts,
        })
    }
}

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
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
}

#[derive(Deserialize)]
struct ProviderQuery {
    provider: Option<Provider>,
}
async fn accounts(
    State(s): State<AdminState>,
    Query(q): Query<ProviderQuery>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(super::dashboard::account_list(&s, q.provider).await?))
}
async fn create_account(
    State(s): State<AdminState>,
    Input(p): Input<AccountPayload>,
) -> Result<impl IntoResponse, ApiError> {
    let a = if let Some(owners) = &s.provider_account_admin {
        let provider = p.provider;
        let change = provider_account_mutation(p, None)?;
        owners
            .provider(provider)
            .upsert(&change)
            .await?
            .try_into()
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
async fn owner_account_update(
    owners: &ProviderAccountAdminClients,
    provider: Provider,
    selector: &str,
    payload: AccountPayload,
    expected: Option<NaiveDateTime>,
) -> Result<crate::accounts::AccountPublic, ApiError> {
    let old = owners.selected(provider, selector).await?;
    if expected.is_some_and(|e| parse_timestamp(&old.updated_at).ok() != Some(e)) {
        return Err(ApiError::conflict(
            "account changed since it was loaded; reload",
        ));
    }
    let change = provider_account_mutation(payload, Some(&old))?;
    owners
        .provider(provider)
        .upsert(&change)
        .await?
        .try_into()
        .map_err(|_| ApiError::unavailable())
}

async fn update_account_state(
    state: &AdminState,
    provider: Provider,
    selector: &str,
    input: AccountUpdate,
) -> Result<crate::accounts::AccountPublic, ApiError> {
    let expected = input
        .expected_updated_at
        .as_deref()
        .map(parse_timestamp)
        .transpose()?;
    if let Some(owners) = &state.provider_account_admin {
        return owner_account_update(owners, provider, selector, input.account, expected).await;
    }
    Ok(state
        .core
        .accounts
        .update(provider, selector, input.account, expected)
        .await?)
}

async fn update_account(
    State(state): State<AdminState>,
    Path((provider, selector)): Path<(Provider, String)>,
    Input(input): Input<AccountUpdate>,
) -> Result<impl IntoResponse, ApiError> {
    let account = update_account_state(&state, provider, &selector, input).await?;
    state
        .publish("management.events", "account.updated", json!(account))
        .await;
    Ok(Json(account))
}
async fn delete_account(
    State(s): State<AdminState>,
    Path((provider, id)): Path<(Provider, String)>,
) -> Result<Json<Value>, ApiError> {
    let actual = if let Some(owners) = &s.provider_account_admin {
        let client = owners.provider(provider);
        let old = owners.selected(provider, &id).await?;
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
        match self {
            Self::Admin(error) => error.into_response(),
            Self::Provider(error) => Self::provider_response(error),
        }
    }
}
impl VerificationFailure {
    fn provider_response(error: provider_verify::VerifyError) -> Response {
        use provider_verify::VerifyErrorKind as Kind;
        let status = match error.kind {
            Kind::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Kind::InvalidCa
            | Kind::InvalidAppId
            | Kind::InvalidPrivateKey
            | Kind::ClientConfiguration => StatusCode::UNPROCESSABLE_ENTITY,
            _ => StatusCode::BAD_GATEWAY,
        };
        let mut detail = json!({
            "version":1,"code":error.kind.code(),
            "message":error.to_string(),"status":status.as_u16(),
        });
        if let Some(upstream) = error.provider_status {
            detail["provider_status"] = json!(upstream);
        }
        (status, Json(json!({"error":detail}))).into_response()
    }
}

#[derive(Clone)]
pub(super) struct CandidateVerificationAdmission {
    slots: Arc<Semaphore>,
    attempts: Arc<Mutex<HashMap<String, VecDeque<Instant>>>>,
}

impl Default for CandidateVerificationAdmission {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(4)),
            attempts: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl CandidateVerificationAdmission {
    async fn admit(&self, subject: &str) -> Result<(), ApiError> {
        let now = Instant::now();
        let mut map = self.attempts.lock().await;
        map.retain(|_, v| {
            v.back()
                .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60))
        });
        Self::record_attempt(&mut map, subject, now)
    }

    fn record_attempt(
        map: &mut HashMap<String, VecDeque<Instant>>,
        subject: &str,
        now: Instant,
    ) -> Result<(), ApiError> {
        if map.len() >= 4096 && !map.contains_key(subject) {
            return Err(Self::rate_limit());
        }
        let bucket = map.entry(subject.to_owned()).or_default();
        while bucket
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            bucket.pop_front();
        }
        if bucket.len() >= 20 {
            return Err(Self::rate_limit());
        }
        bucket.push_back(now);
        Ok(())
    }

    fn rate_limit() -> ApiError {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "candidate verification rate limit exceeded".into(),
        )
    }

    async fn verify(
        &self,
        account: &crate::accounts::ResolvedAccount,
    ) -> Result<Value, VerificationFailure> {
        tokio::time::timeout(Duration::from_secs(20), self.verify_admitted(account))
            .await
            .map_err(|_| {
                provider_verify::VerifyError::from(provider_verify::VerifyErrorKind::Timeout)
            })?
    }

    async fn verify_admitted(
        &self,
        account: &crate::accounts::ResolvedAccount,
    ) -> Result<Value, VerificationFailure> {
        let _slot = self
            .slots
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
    }
}

impl Candidate {
    fn validate(&self) -> Result<(), ApiError> {
        if self.draft_revision.is_empty()
            || self.draft_revision.len() > 128
            || self.account_id.len() > 36
            || self.account.credential.len() > 131072
        {
            return Err(ApiError::bad("invalid candidate request"));
        }
        Ok(())
    }
}

fn auth_identity_unchanged(
    old: &briareus_provider_accounts::AccountPublic,
    proposed: &briareus_provider_accounts::AccountPublic,
) -> bool {
    old.enabled
        && proposed.auth_type == old.auth_type
        && proposed.base_url == old.base_url
        && proposed.external_id == old.external_id
        && proposed.verify_tls == old.verify_tls
        && proposed.ca_cert_pem == old.ca_cert_pem
}

async fn verify_existing_owner(
    client: &ProviderAccountAdminClient,
    old: Option<briareus_provider_accounts::AccountPublic>,
    proposed: &briareus_provider_accounts::AccountPublic,
) -> Result<Value, VerificationFailure> {
    let old = old.ok_or_else(|| ApiError::validation("credential required for new account"))?;
    if !auth_identity_unchanged(&old, proposed) {
        return Err(
            ApiError::validation("new credential required when authentication changes").into(),
        );
    }
    client
        .verify_account(&old.id)
        .await
        .map_err(ApiError::from)
        .map_err(Into::into)
}

async fn verify_submitted_owner_candidate(
    state: &AdminState,
    change: briareus_provider_accounts::AccountMutation,
) -> Result<Value, VerificationFailure> {
    let account: crate::accounts::AccountPublic = change
        .public
        .try_into()
        .map_err(|_| ApiError::unavailable())?;
    let credential = change
        .credential
        .ok_or_else(|| ApiError::validation("credential required"))?;
    state
        .verification
        .verify(&crate::accounts::ResolvedAccount {
            account,
            credential,
        })
        .await
}

async fn verify_owner_candidate(
    state: &AdminState,
    owners: &ProviderAccountAdminClients,
    input: &Candidate,
) -> Result<Value, VerificationFailure> {
    let client = owners.provider(input.account.provider);
    let selected = if input.account_id.is_empty() {
        None
    } else {
        Some(
            owners
                .selected(input.account.provider, &input.account_id)
                .await?,
        )
    };
    let supplied_credential = !input.account.credential.trim().is_empty();
    let change = provider_account_mutation(input.account.clone(), selected.as_ref())?;
    if supplied_credential {
        return verify_submitted_owner_candidate(state, change).await;
    }
    verify_existing_owner(client, selected, &change.public).await
}

async fn candidate_verification(
    state: &AdminState,
    input: &Candidate,
) -> Result<Value, VerificationFailure> {
    if let Some(owners) = &state.provider_account_admin {
        return verify_owner_candidate(state, owners, input).await;
    }
    let candidate = state
        .core
        .accounts
        .candidate(input.account.clone(), &input.account_id)
        .await?;
    state.verification.verify(&candidate).await
}

fn candidate_result(input: &Candidate, verified: &Value) -> Value {
    let provider = input.account.provider;
    let mut result = json!({
        "ok": true, "provider": provider, "draft_revision": input.draft_revision,
    });
    if provider.supports_commit_identity() {
        result["default_commit_identity"] = verified["default_commit_identity"].clone();
    }
    result
}

async fn verify_candidate(
    State(state): State<AdminState>,
    Extension(principal): Extension<Principal>,
    Input(input): Input<Candidate>,
) -> Result<Json<Value>, VerificationFailure> {
    input.validate()?;
    state.verification.admit(&principal.subject).await?;
    let verified = candidate_verification(&state, &input).await?;
    Ok(Json(candidate_result(&input, &verified)))
}

async fn verified_account(
    state: &AdminState,
    provider: Provider,
    selector: &str,
) -> Result<(String, Value), VerificationFailure> {
    if let Some(owners) = &state.provider_account_admin {
        let stored = owners.selected(provider, selector).await?;
        if !stored.enabled {
            return Err(ApiError::not_found("account disabled").into());
        }
        let verified = owners
            .provider(provider)
            .verify_account(&stored.id)
            .await
            .map_err(ApiError::from)?;
        return Ok((stored.id, verified));
    }
    let account = state.core.accounts.resolve(provider, selector).await?;
    let verified = state.verification.verify(&account).await?;
    Ok((account.account.id, verified))
}

async fn verify_account(
    State(state): State<AdminState>,
    Path((provider, selector)): Path<(Provider, String)>,
) -> Result<Json<Value>, VerificationFailure> {
    let (actual, result) = verified_account(&state, provider, &selector).await?;
    state
        .publish(
            "management.events",
            "account.verified",
            json!({"id":actual,"provider":provider,"ok":true}),
        )
        .await;
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_admission_bounds_and_rolling_window_do_not_reuse_stale_counts() {
        let mut attempts = HashMap::new();
        let now = Instant::now();
        for _ in 0..20 {
            CandidateVerificationAdmission::record_attempt(&mut attempts, "alice", now).unwrap();
        }
        let denied = CandidateVerificationAdmission::record_attempt(&mut attempts, "alice", now)
            .unwrap_err();
        assert_eq!(denied.0, StatusCode::TOO_MANY_REQUESTS);
        CandidateVerificationAdmission::record_attempt(
            &mut attempts,
            "alice",
            now + Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(attempts["alice"].len(), 1);
    }

    #[test]
    fn candidate_admission_rejects_unbounded_unique_subjects() {
        let mut attempts = HashMap::new();
        let now = Instant::now();
        for index in 0..4096 {
            CandidateVerificationAdmission::record_attempt(
                &mut attempts,
                &format!("subject-{index}"),
                now,
            )
            .unwrap();
        }
        let denied =
            CandidateVerificationAdmission::record_attempt(&mut attempts, "unseen-subject", now)
                .unwrap_err();
        assert_eq!(denied.0, StatusCode::TOO_MANY_REQUESTS);
    }
}
