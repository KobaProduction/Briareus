mod analysis_vocabulary;
mod hand_guidance;
mod update;

use crate::{
    admin::{AdminState, ApiError},
    policies::{
        BrowserPolicy, CommitIdentity, GitPolicy, GitProvider, SignozPolicy, TerminalPolicy,
    },
};
use axum::{Json, Router, extract::State, routing::get};
use briareus_provider_accounts::{GitRuntimePolicy, SignozRuntimePolicy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

#[derive(Serialize)]
struct Settings {
    terminal: TerminalPolicy,
    browser: BrowserPolicy,
    github: GitPolicy,
    gitlab: GitPolicy,
    analysis: Value,
    analysis_error: String,
    revision: String,
}
impl Settings {
    fn revision(&self) -> String {
        let v = json!({"terminal":self.terminal,"browser":self.browser,
            "github":self.github,"gitlab":self.gitlab,"analysis_idle_timeout_seconds":self.analysis["idle_timeout_seconds"].as_f64().unwrap_or(900.0)});
        format!("{:x}", Sha256::digest(v.to_string()))
    }
}
async fn reverse(s: &AdminState, idle: Option<f64>) -> Result<Value, ApiError> {
    if !s.hands.connected("ghidra").await {
        if idle.is_some_and(|seconds| seconds != 900.0) {
            return Err(ApiError::unavailable());
        }
        return Ok(unavailable_analysis());
    }
    let (tool, arguments) = match idle {
        Some(seconds) => (
            "set_project_idle_timeout",
            json!({"idle_timeout_seconds":seconds}),
        ),
        None => ("project_session_settings", json!({})),
    };
    let value = s.hands.call("ghidra", tool, arguments).await?;
    validate_reverse_settings(value)
}

fn validate_reverse_settings(value: Value) -> Result<Value, ApiError> {
    if !value.is_object() || value["idle_timeout_seconds"].as_f64().is_none() {
        return Err(ApiError::provider());
    }
    Ok(value)
}
fn git_projection(policy: GitRuntimePolicy) -> GitPolicy {
    GitPolicy {
        local_first_guidance: policy.local_first_guidance,
        local_git_transport_enabled: policy.local_git_transport_enabled,
        remote_source_mutations_enabled: policy.remote_source_mutations_enabled,
        commit_identity: CommitIdentity::default(),
    }
}

fn unavailable_analysis() -> Value {
    json!({"idle_timeout_seconds":900.0,"auto_release_enabled":true,"source":"unavailable"})
}

async fn terminal_snapshot(s: &AdminState) -> Result<TerminalPolicy, ApiError> {
    if s.provider_account_admin.is_none() {
        return s.core.policies.terminal().await.map_err(Into::into);
    }
    // Never use stale Panel limits when the Server owner is unavailable.
    if !s.hands.connected("server").await {
        return Err(ApiError::unavailable());
    }
    Ok(crate::server_admin::read(&s.core.token).await?.policy)
}

async fn browser_snapshot(s: &AdminState) -> Result<BrowserPolicy, ApiError> {
    if s.provider_account_admin.is_none() {
        return s.core.policies.browser().await.map_err(Into::into);
    }
    crate::playwright_admin::read(&s.core.token)
        .await?
        .external_runtime_policy
        .ok_or_else(ApiError::unavailable)?
        .normalized()
        .map_err(Into::into)
}

async fn git_snapshot(s: &AdminState) -> Result<(GitPolicy, GitPolicy), ApiError> {
    if let Some(owners) = &s.provider_account_admin {
        let (github, gitlab) =
            tokio::try_join!(owners.github.git_policy(), owners.gitlab.git_policy())?;
        return Ok((git_projection(github), git_projection(gitlab)));
    }
    tokio::try_join!(
        s.core.policies.git(GitProvider::Github),
        s.core.policies.git(GitProvider::Gitlab)
    )
    .map_err(Into::into)
}

async fn analysis_snapshot(s: &AdminState) -> (Value, String) {
    match reverse(s, None).await {
        Ok(value) => (value, String::new()),
        Err(_) => (
            unavailable_analysis(),
            "analysis service unavailable".into(),
        ),
    }
}

async fn snapshot(s: &AdminState) -> Result<Settings, ApiError> {
    let terminal = terminal_snapshot(s).await?;
    let browser = browser_snapshot(s).await?;
    let (github, gitlab) = git_snapshot(s).await?;
    let (analysis, analysis_error) = analysis_snapshot(s).await;
    let mut result = Settings {
        terminal,
        browser,
        github,
        gitlab,
        analysis,
        analysis_error,
        revision: String::new(),
    };
    result.revision = result.revision();
    Ok(result)
}

// Typed wire defaults distinguish an omitted legacy setting from an explicit
// zero. Transparent scalars retain the existing request JSON shape.
#[derive(Clone, Copy, Deserialize)]
#[serde(transparent)]
struct ExecutionTimeoutSeconds(i32);
impl Default for ExecutionTimeoutSeconds {
    fn default() -> Self {
        Self(21600)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(transparent)]
struct JobRuntimeSeconds(i32);
impl Default for JobRuntimeSeconds {
    fn default() -> Self {
        Self(43200)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(transparent)]
struct AnalysisIdleSeconds(f64);
impl Default for AnalysisIdleSeconds {
    fn default() -> Self {
        Self(900.0)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Payload {
    expected_revision: String,
    terminal_max_concurrent_processes: Option<i32>,
    terminal_max_exec_timeout_seconds: ExecutionTimeoutSeconds,
    terminal_max_job_runtime_seconds: JobRuntimeSeconds,
    browser_external_enabled: Option<bool>,
    browser_external_mcp_url: Option<String>,
    browser_call_timeout_seconds: Option<i32>,
    browser_auto_disconnect_enabled: Option<bool>,
    browser_idle_timeout_seconds: Option<i32>,
    browser_profile_dir_name: Option<String>,
    browser_extension_token: Zeroizing<String>,
    browser_clear_extension_token: bool,
    github_local_first_guidance: Option<bool>,
    github_local_git_transport_enabled: Option<bool>,
    github_remote_source_mutations_enabled: Option<bool>,
    github_commit_identity: Option<CommitIdentity>,
    gitlab_local_first_guidance: Option<bool>,
    gitlab_local_git_transport_enabled: Option<bool>,
    gitlab_remote_source_mutations_enabled: Option<bool>,
    gitlab_commit_identity: Option<CommitIdentity>,
    reverse_idle_timeout_seconds: AnalysisIdleSeconds,
}
fn guidance_settings_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/guidance/{hand}/settings/default",
            get(hand_guidance::read_default_limit).put(hand_guidance::update_default_limit),
        )
        .route(
            "/admin/api/guidance/{hand}/settings",
            get(hand_guidance::read_settings).put(hand_guidance::update_settings),
        )
}

fn guidance_routes() -> Router<AdminState> {
    guidance_settings_routes()
        .route(
            "/admin/api/guidance/{hand}/tools",
            get(hand_guidance::read_tools).delete(hand_guidance::delete_retired),
        )
        .route(
            "/admin/api/guidance/{hand}/base",
            axum::routing::put(hand_guidance::update_base),
        )
        .route(
            "/admin/api/guidance/{hand}",
            get(hand_guidance::read).put(hand_guidance::update),
        )
}

pub fn routes() -> Router<AdminState> {
    guidance_routes()
        .route("/admin/api/settings", get(settings).put(update::update))
        .route(
            "/admin/api/settings/grafana",
            get(grafana).put(grafana_update),
        )
        .route("/admin/api/settings/signoz", get(signoz).put(signoz_update))
        .route(
            "/admin/api/settings/analysis-vocabulary",
            get(analysis_vocabulary_read).put(analysis_vocabulary_update),
        )
}
async fn settings(State(s): State<AdminState>) -> Result<Json<Settings>, ApiError> {
    Ok(Json(snapshot(&s).await?))
}
async fn grafana(
    State(s): State<AdminState>,
) -> Result<Json<briareus_grafana_policy::Snapshot>, ApiError> {
    Ok(Json(s.core.grafana_policy.read().await?))
}
async fn grafana_update(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<briareus_grafana_policy::PolicyUpdate>,
) -> Result<Json<briareus_grafana_policy::Snapshot>, ApiError> {
    Ok(Json(s.core.grafana_policy.update(p).await?))
}

async fn analysis_vocabulary_read(
    State(s): State<AdminState>,
) -> Result<Json<analysis_vocabulary::Snapshot>, ApiError> {
    Ok(Json(analysis_vocabulary::read(&s.core.token).await?))
}

async fn analysis_vocabulary_update(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<analysis_vocabulary::Update>,
) -> Result<Json<analysis_vocabulary::Snapshot>, ApiError> {
    let saved = analysis_vocabulary::update(&s.core.token, input).await?;
    s.publish(
        "management.events",
        "analysis.vocabulary.updated",
        json!({
            "vocabulary":saved.vocabulary
        }),
    )
    .await;
    Ok(Json(saved))
}
fn signoz_projection(p: SignozRuntimePolicy) -> Result<SignozPolicy, ApiError> {
    serde_json::from_value(serde_json::to_value(p).map_err(|_| ApiError::unavailable())?)
        .map_err(|_| ApiError::unavailable())
}
async fn signoz(State(s): State<AdminState>) -> Result<Json<SignozPolicy>, ApiError> {
    if let Some(owners) = &s.provider_account_admin {
        return Ok(Json(signoz_projection(
            owners.signoz.signoz_policy().await?,
        )?));
    }
    Ok(Json(s.core.policies.signoz().await?))
}
fn validate_signoz_grants(
    policy: &SignozPolicy,
    account_is_current: impl Fn(&crate::policies::SignozGrant) -> bool,
) -> Result<(), ApiError> {
    if !policy.grants.iter().all(account_is_current) {
        return Err(ApiError::conflict(
            "SigNoz account changed or disabled; reload",
        ));
    }
    Ok(())
}

async fn update_owned_signoz(
    owner: &briareus_provider_accounts::ProviderAccountAdminClient,
    policy: &SignozPolicy,
) -> Result<SignozPolicy, ApiError> {
    let accounts = owner.list().await?;
    validate_signoz_grants(policy, |grant| {
        accounts.iter().any(|account| {
            account.enabled
                && account.id == grant.account_id
                && account.updated_at == grant.account_revision
        })
    })?;
    let mut next: SignozRuntimePolicy =
        serde_json::from_value(serde_json::to_value(policy).map_err(|_| ApiError::unavailable())?)
            .map_err(|_| ApiError::validation("invalid SigNoz grants"))?;
    next.revision += 1;
    let updated = owner.update_signoz_policy(policy.revision, &next).await?;
    signoz_projection(updated)
}

async fn update_local_signoz(
    s: &AdminState,
    policy: SignozPolicy,
) -> Result<SignozPolicy, ApiError> {
    let accounts = s
        .core
        .accounts
        .list(Some(crate::accounts::Provider::Signoz))
        .await?;
    validate_signoz_grants(&policy, |grant| {
        accounts.accounts.iter().any(|account| {
            account.enabled
                && account.id == grant.account_id
                && account.updated_at == grant.account_revision
        })
    })?;
    Ok(s.core.policies.set_signoz(policy).await?)
}

async fn signoz_update(
    State(s): State<AdminState>,
    crate::admin::Input(policy): crate::admin::Input<SignozPolicy>,
) -> Result<Json<SignozPolicy>, ApiError> {
    let policy = policy.normalized()?;
    let applied = if let Some(owners) = &s.provider_account_admin {
        update_owned_signoz(&owners.signoz, &policy).await?
    } else {
        update_local_signoz(&s, policy).await?
    };
    Ok(Json(applied))
}
