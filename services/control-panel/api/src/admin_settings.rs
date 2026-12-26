mod analysis_vocabulary;
mod hand_guidance;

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
            "worker_control",
            json!({"operation":"set_project_idle_timeout","idle_timeout_seconds":seconds}),
        ),
        None => (
            "project_read",
            json!({"operation":"project_session_settings"}),
        ),
    };
    let value = s.hands.call("analysis-g", tool, arguments).await?;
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
        .route("/admin/api/settings", get(settings).put(update))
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
// A validated write request, separate from the wire payload and owner-specific I/O.
struct RequestedPolicies {
    terminal: TerminalPolicy,
    browser: BrowserPolicy,
    github: GitPolicy,
    gitlab: GitPolicy,
}

struct GitPolicyPatch<'a> {
    local_first_guidance: Option<bool>,
    local_git_transport_enabled: Option<bool>,
    remote_source_mutations_enabled: Option<bool>,
    commit_identity: &'a Option<CommitIdentity>,
}

impl GitPolicyPatch<'_> {
    fn apply(self, current: &GitPolicy) -> Result<GitPolicy, ApiError> {
        let mut policy = current.clone();
        if let Some(value) = self.local_first_guidance {
            policy.local_first_guidance = value;
        }
        if let Some(value) = self.local_git_transport_enabled {
            policy.local_git_transport_enabled = value;
        }
        if let Some(value) = self.remote_source_mutations_enabled {
            policy.remote_source_mutations_enabled = value;
        }
        policy.commit_identity = self
            .commit_identity
            .as_ref()
            .cloned()
            .unwrap_or_else(|| current.commit_identity.clone())
            .normalized()?;
        Ok(policy)
    }
}

impl Payload {
    fn validate_bounds(&self, current: &Settings) -> Result<(), ApiError> {
        if !self.expected_revision.is_empty() && self.expected_revision != current.revision {
            return Err(ApiError::conflict(
                "settings changed since they were loaded; reload before saving",
            ));
        }
        if !self.reverse_idle_timeout_seconds.0.is_finite()
            || !(0.0..=86400.0).contains(&self.reverse_idle_timeout_seconds.0)
            || self.expected_revision.len() > 64
            || self.browser_extension_token.len() > 4096
        {
            return Err(ApiError::bad("invalid settings bounds"));
        }
        Ok(())
    }

    fn terminal_policy(&self, current: &TerminalPolicy) -> TerminalPolicy {
        TerminalPolicy {
            max_concurrent_processes: self
                .terminal_max_concurrent_processes
                .unwrap_or(current.max_concurrent_processes),
            max_exec_timeout_seconds: self.terminal_max_exec_timeout_seconds.0,
            max_job_runtime_seconds: self.terminal_max_job_runtime_seconds.0,
        }
    }

    fn extension_token_configured(&self, current: &BrowserPolicy) -> bool {
        if self.browser_clear_extension_token {
            false
        } else if !self.browser_extension_token.trim().is_empty() {
            true
        } else {
            current.extension_token_configured
        }
    }

    fn apply_browser_connection(&self, policy: &mut BrowserPolicy) {
        if let Some(value) = self.browser_external_enabled {
            policy.external_enabled = value;
        }
        if let Some(value) = &self.browser_external_mcp_url {
            policy.external_mcp_url = value.clone();
        }
        if let Some(value) = self.browser_call_timeout_seconds {
            policy.call_timeout_seconds = value;
        }
    }

    fn apply_browser_lifecycle(&self, policy: &mut BrowserPolicy) {
        if let Some(value) = self.browser_auto_disconnect_enabled {
            policy.auto_disconnect_enabled = value;
        }
        if let Some(value) = self.browser_idle_timeout_seconds {
            policy.idle_timeout_seconds = value;
        }
        if let Some(value) = &self.browser_profile_dir_name {
            policy.profile_dir_name = value.clone();
        }
    }

    fn browser_policy(&self, current: &BrowserPolicy) -> Result<BrowserPolicy, ApiError> {
        let mut policy = current.clone();
        self.apply_browser_connection(&mut policy);
        self.apply_browser_lifecycle(&mut policy);
        policy.extension_token_configured = self.extension_token_configured(current);
        Ok(policy.normalized()?)
    }

    fn git_policies(&self, current: &Settings) -> Result<(GitPolicy, GitPolicy), ApiError> {
        let github = GitPolicyPatch {
            local_first_guidance: self.github_local_first_guidance,
            local_git_transport_enabled: self.github_local_git_transport_enabled,
            remote_source_mutations_enabled: self.github_remote_source_mutations_enabled,
            commit_identity: &self.github_commit_identity,
        }
        .apply(&current.github)?;
        let gitlab = GitPolicyPatch {
            local_first_guidance: self.gitlab_local_first_guidance,
            local_git_transport_enabled: self.gitlab_local_git_transport_enabled,
            remote_source_mutations_enabled: self.gitlab_remote_source_mutations_enabled,
            commit_identity: &self.gitlab_commit_identity,
        }
        .apply(&current.gitlab)?;
        Ok((github, gitlab))
    }

    fn requested_policies(&self, current: &Settings) -> Result<RequestedPolicies, ApiError> {
        let terminal = self.terminal_policy(&current.terminal);
        let browser = self.browser_policy(&current.browser)?;
        terminal.validate()?;
        if !self.browser_extension_token.trim().is_empty() && self.browser_clear_extension_token {
            return Err(ApiError::bad(
                "cannot set and clear external browser extension token together",
            ));
        }
        let (github, gitlab) = self.git_policies(current)?;
        Ok(RequestedPolicies {
            terminal,
            browser,
            github,
            gitlab,
        })
    }

    fn validate_owner_boundary(
        &self,
        current: &Settings,
        requested: &RequestedPolicies,
    ) -> Result<(), ApiError> {
        if !self.browser_extension_token.trim().is_empty() || self.browser_clear_extension_token {
            return Err(ApiError::bad("retired browser extension token setting"));
        }
        if requested.github.commit_identity != current.github.commit_identity
            || requested.gitlab.commit_identity != current.gitlab.commit_identity
        {
            return Err(ApiError::validation(
                "configure Git commit identity on the selected account",
            ));
        }
        Ok(())
    }
}

fn next_git_runtime(current: &GitRuntimePolicy, requested: &GitPolicy) -> Option<GitRuntimePolicy> {
    if (
        current.local_first_guidance,
        current.local_git_transport_enabled,
        current.remote_source_mutations_enabled,
    ) == (
        requested.local_first_guidance,
        requested.local_git_transport_enabled,
        requested.remote_source_mutations_enabled,
    ) {
        return None;
    }
    Some(GitRuntimePolicy {
        revision: current.revision + 1,
        local_first_guidance: requested.local_first_guidance,
        local_git_transport_enabled: requested.local_git_transport_enabled,
        remote_source_mutations_enabled: requested.remote_source_mutations_enabled,
    })
}

async fn apply_owner_git(
    owner: &briareus_provider_accounts::ProviderAccountAdminClient,
    requested: &GitPolicy,
) -> Result<GitPolicy, ApiError> {
    let current = owner.git_policy().await?;
    let applied = if let Some(next) = next_git_runtime(&current, requested) {
        owner.update_git_policy(current.revision, &next).await?
    } else {
        current
    };
    Ok(git_projection(applied))
}

async fn apply_git(
    s: &AdminState,
    github: GitPolicy,
    gitlab: GitPolicy,
) -> Result<(GitPolicy, GitPolicy), ApiError> {
    if let Some(owners) = &s.provider_account_admin {
        let github = apply_owner_git(&owners.github, &github).await?;
        let gitlab = apply_owner_git(&owners.gitlab, &gitlab).await?;
        return Ok((github, gitlab));
    }
    tokio::try_join!(
        s.core.policies.set_git(GitProvider::Github, github),
        s.core.policies.set_git(GitProvider::Gitlab, gitlab)
    )
    .map_err(Into::into)
}

async fn apply_owner_terminal(
    s: &AdminState,
    current: &TerminalPolicy,
    requested: TerminalPolicy,
) -> Result<TerminalPolicy, ApiError> {
    if !s.hands.connected("server").await {
        return if &requested == current {
            Ok(current.clone())
        } else {
            Err(ApiError::unavailable())
        };
    }
    let old = crate::server_admin::read(&s.core.token).await?;
    if old.policy == requested {
        return Ok(old.policy);
    }
    let next = crate::server_admin::Revisioned {
        revision: old.revision,
        policy: requested,
    };
    Ok(crate::server_admin::update(&s.core.token, next)
        .await?
        .policy)
}

async fn apply_terminal(
    s: &AdminState,
    current: &TerminalPolicy,
    requested: TerminalPolicy,
) -> Result<TerminalPolicy, ApiError> {
    if s.provider_account_admin.is_some() {
        return apply_owner_terminal(s, current, requested).await;
    }
    s.core
        .events
        .terminal_policy(&s.core.policies, Some(requested))
        .await
        .map_err(Into::into)
}

async fn apply_local_browser(
    s: &AdminState,
    requested: BrowserPolicy,
    input: &Payload,
) -> Result<BrowserPolicy, ApiError> {
    let token = input.browser_extension_token.trim();
    s.core
        .policies
        .set_browser(
            requested,
            (!token.is_empty()).then_some(token),
            input.browser_clear_extension_token,
        )
        .await
        .map_err(Into::into)
}

async fn apply_owner_browser(
    s: &AdminState,
    requested: BrowserPolicy,
) -> Result<BrowserPolicy, ApiError> {
    let mut config = crate::playwright_admin::read(&s.core.token).await?;
    if config.external_runtime_policy.as_ref() == Some(&requested) {
        return Ok(requested);
    }
    // Preserve the managed-session endpoint; the Playwright owner enforces CAS.
    config.external_runtime_policy = Some(requested);
    let updated = crate::playwright_admin::update(&s.core.token, config).await?;
    updated
        .external_runtime_policy
        .ok_or_else(ApiError::unavailable)
}

async fn apply_browser(
    s: &AdminState,
    requested: BrowserPolicy,
    input: &Payload,
) -> Result<BrowserPolicy, ApiError> {
    if s.provider_account_admin.is_some() {
        return apply_owner_browser(s, requested).await;
    }
    apply_local_browser(s, requested, input).await
}

async fn apply_requested(
    s: &AdminState,
    current: &Settings,
    requested: RequestedPolicies,
    input: &Payload,
) -> Result<Settings, ApiError> {
    // Preserve the existing owner mutation order; no unsafe retry after an unknown outcome.
    let analysis = reverse(s, Some(input.reverse_idle_timeout_seconds.0)).await?;
    let terminal = apply_terminal(s, &current.terminal, requested.terminal).await?;
    let browser = apply_browser(s, requested.browser, input).await?;
    let (github, gitlab) = apply_git(s, requested.github, requested.gitlab).await?;
    let mut result = Settings {
        terminal,
        browser,
        github,
        gitlab,
        analysis,
        analysis_error: String::new(),
        revision: String::new(),
    };
    result.revision = result.revision();
    Ok(result)
}

async fn update(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<Payload>,
) -> Result<Json<Settings>, ApiError> {
    let _guard = s.settings_lock.lock().await;
    let current = snapshot(&s).await?;
    input.validate_bounds(&current)?;
    let requested = input.requested_policies(&current)?;
    if s.provider_account_admin.is_some() {
        // Preflight owner-only prohibitions before any provider mutation.
        input.validate_owner_boundary(&current, &requested)?;
    }
    let result = apply_requested(&s, &current, requested, &input).await?;
    s.publish("management.events", "settings.updated", json!(result))
        .await;
    Ok(Json(result))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_fixture() -> Settings {
        let mut settings = Settings {
            terminal: TerminalPolicy::default(),
            browser: BrowserPolicy::default(),
            github: GitPolicy::default(),
            gitlab: GitPolicy::default(),
            analysis: unavailable_analysis(),
            analysis_error: String::new(),
            revision: String::new(),
        };
        settings.revision = settings.revision();
        settings
    }

    fn assert_omitted_legacy_seconds() {
        let missing: Payload = serde_json::from_value(json!({})).unwrap();
        assert_eq!(missing.terminal_max_exec_timeout_seconds.0, 21600);
        assert_eq!(missing.terminal_max_job_runtime_seconds.0, 43200);
        assert_eq!(missing.reverse_idle_timeout_seconds.0, 900.0);
    }

    fn assert_explicit_zero_is_not_the_default() {
        let explicit_zero: Payload = serde_json::from_value(json!({
            "terminal_max_exec_timeout_seconds": 0
        }))
        .unwrap();
        assert_eq!(explicit_zero.terminal_max_exec_timeout_seconds.0, 0);
        assert!(
            explicit_zero
                .requested_policies(&settings_fixture())
                .is_err()
        );
        assert!(
            serde_json::from_value::<Payload>(json!({
                "terminal_max_exec_timeout_seconds": null
            }))
            .is_err()
        );
    }

    #[test]
    fn omitted_legacy_seconds_retain_defaults_but_explicit_zero_is_rejected() {
        assert_omitted_legacy_seconds();
        assert_explicit_zero_is_not_the_default();
    }

    #[test]
    fn partial_settings_patch_preserves_unmentioned_owner_values() {
        let mut current = settings_fixture();
        current.browser.auto_disconnect_enabled = true;
        current.browser.idle_timeout_seconds = 720;
        let request = Payload {
            browser_external_enabled: Some(true),
            browser_external_mcp_url: Some("https://example.test/mcp".into()),
            github_remote_source_mutations_enabled: Some(true),
            ..Payload::default()
        };
        let desired = request.requested_policies(&current).unwrap();
        assert_eq!(desired.browser.external_mcp_url, "https://example.test/mcp");
        assert!(desired.browser.external_enabled);
        assert!(desired.browser.auto_disconnect_enabled);
        assert_eq!(desired.browser.idle_timeout_seconds, 720);
        assert!(desired.github.remote_source_mutations_enabled);
        assert_eq!(desired.gitlab, current.gitlab);
        assert_eq!(desired.terminal, current.terminal);
    }

    #[test]
    fn settings_preflight_rejects_stale_revision_and_invalid_token_modes() {
        let current = settings_fixture();
        let mut request = Payload {
            expected_revision: "stale".into(),
            ..Payload::default()
        };
        assert!(request.validate_bounds(&current).is_err());
        request.expected_revision = current.revision.clone();
        assert!(request.validate_bounds(&current).is_ok());
        request.browser_extension_token = Zeroizing::new("new-secret".into());
        request.browser_clear_extension_token = true;
        assert!(request.requested_policies(&current).is_err());
    }

    #[test]
    fn owner_preflight_forbids_retired_token_and_global_git_identity_writes() {
        let current = settings_fixture();
        let mut request = Payload {
            browser_extension_token: Zeroizing::new("new-secret".into()),
            ..Payload::default()
        };
        let desired = request.requested_policies(&current).unwrap();
        assert!(request.validate_owner_boundary(&current, &desired).is_err());
        request.browser_extension_token = Zeroizing::new(String::new());
        request.github_commit_identity = Some(CommitIdentity {
            name: "Account Author".into(),
            email: "author@example.test".into(),
        });
        let desired = request.requested_policies(&current).unwrap();
        assert!(request.validate_owner_boundary(&current, &desired).is_err());
    }

    #[test]
    fn owner_git_policy_is_noop_unless_runtime_flags_change() {
        let current = GitRuntimePolicy {
            revision: 12,
            local_first_guidance: true,
            local_git_transport_enabled: true,
            remote_source_mutations_enabled: false,
        };
        let mut requested = git_projection(current.clone());
        assert!(next_git_runtime(&current, &requested).is_none());
        requested.remote_source_mutations_enabled = true;
        let next = next_git_runtime(&current, &requested).unwrap();
        assert_eq!(next.revision, 13);
        assert!(next.remote_source_mutations_enabled);
        assert_eq!(current.revision, 12);
    }

    #[test]
    fn signoz_grants_require_the_selected_account_and_revision() {
        let policy = SignozPolicy {
            revision: 1,
            grants: vec![crate::policies::SignozGrant {
                account_id: "account-1".into(),
                account_revision: "revision-1".into(),
                test_notifications_enabled: true,
            }],
        };
        let matching = |g: &crate::policies::SignozGrant| {
            g.account_id == "account-1" && g.account_revision == "revision-1"
        };
        assert!(validate_signoz_grants(&policy, matching).is_ok());
        let stale = |g: &crate::policies::SignozGrant| {
            g.account_id == "account-1" && g.account_revision == "revision-0"
        };
        assert!(validate_signoz_grants(&policy, stale).is_err());
    }
}
