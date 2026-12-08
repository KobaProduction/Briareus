use crate::{
    admin::{AdminState, ApiError},
    policies::{
        AuditPolicy, BrowserPolicy, CommitIdentity, GitPolicy, GitProvider, SignozPolicy,
        TerminalPolicy,
    },
};
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use briareus_owner_accounts::{GitRuntimePolicy, SignozRuntimePolicy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

#[derive(Serialize)]
struct Settings {
    management: AuditPolicy,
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
        let v = json!({"management":self.management,"terminal":self.terminal,"browser":self.browser,
            "github":self.github,"gitlab":self.gitlab,"analysis_idle_timeout_seconds":self.analysis["idle_timeout_seconds"].as_f64().unwrap_or(900.0)});
        format!("{:x}", Sha256::digest(v.to_string()))
    }
}
async fn reverse(s: &AdminState, idle: Option<f64>) -> Result<Value, ApiError> {
    if !s.hands.connected("ghidra").await {
        if idle.is_some_and(|v| v != 900.0) {
            return Err(ApiError::unavailable());
        }
        return Ok(
            json!({"idle_timeout_seconds":900.0,"auto_release_enabled":true,"source":"unavailable"}),
        );
    }
    let v = if let Some(v) = idle {
        s.hands
            .call(
                "analysis-g",
                "set_project_idle_timeout",
                json!({"idle_timeout_seconds":v}),
            )
            .await?
    } else {
        s.hands
            .call("analysis-g", "project_session_settings", json!({}))
            .await?
    };
    if !v.is_object() || v["idle_timeout_seconds"].as_f64().is_none() {
        return Err(ApiError::provider());
    }
    Ok(v)
}
fn git_projection(policy: GitRuntimePolicy) -> GitPolicy {
    GitPolicy {
        local_first_guidance: policy.local_first_guidance,
        local_git_transport_enabled: policy.local_git_transport_enabled,
        remote_source_mutations_enabled: policy.remote_source_mutations_enabled,
        commit_identity: CommitIdentity::default(),
    }
}

async fn snapshot(s: &AdminState) -> Result<Settings, ApiError> {
    let p = &s.core.policies;
    let management = p.audit().await?;
    // Server is optional on a V1 node. An absent Server must not make all
    // administrative settings unreadable; its legacy row is display-only.
    let terminal = if s.owners.is_some() && s.hands.connected("server").await {
        crate::server_admin::read(&s.core.token).await?.policy
    } else {
        p.terminal().await?
    };
    // In production the Panel reads the owner's durable browser policy.
    // Its legacy database is retained only for old local/test fixtures and
    // encrypted launcher migration, never as the runtime policy authority.
    let browser = if s.owners.is_some() {
        crate::playwright_admin::read(&s.core.token)
            .await?
            .external_runtime_policy
            .ok_or_else(ApiError::unavailable)?
            .normalized()?
    } else {
        p.browser().await?
    };
    let (github, gitlab) = if let Some(owners) = &s.owners {
        let (github, gitlab) =
            tokio::try_join!(owners.github.git_policy(), owners.gitlab.git_policy())?;
        (git_projection(github), git_projection(gitlab))
    } else {
        tokio::try_join!(p.git(GitProvider::Github), p.git(GitProvider::Gitlab))?
    };
    let (analysis, analysis_error) = match reverse(s, None).await {
        Ok(v) => (v, String::new()),
        Err(_) => (
            json!({"idle_timeout_seconds":900.0,"auto_release_enabled":true,"source":"unavailable"}),
            "analysis service unavailable".into(),
        ),
    };
    let mut r = Settings {
        management,
        terminal,
        browser,
        github,
        gitlab,
        analysis,
        analysis_error,
        revision: String::new(),
    };
    r.revision = r.revision();
    Ok(r)
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Payload {
    expected_revision: String,
    logging_enabled: bool,
    logging_capture_payloads: bool,
    logging_retention_days: i32,
    logging_max_records: i32,
    maintenance_interval_minutes: i32,
    terminal_max_concurrent_processes: Option<i32>,
    terminal_max_exec_timeout_seconds: i32,
    terminal_max_job_runtime_seconds: i32,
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
    reverse_idle_timeout_seconds: f64,
}
impl Default for Payload {
    fn default() -> Self {
        Self {
            expected_revision: String::new(),
            logging_enabled: true,
            logging_capture_payloads: true,
            logging_retention_days: 30,
            logging_max_records: 10000,
            maintenance_interval_minutes: 60,
            terminal_max_concurrent_processes: None,
            terminal_max_exec_timeout_seconds: 21600,
            terminal_max_job_runtime_seconds: 43200,
            browser_external_enabled: None,
            browser_external_mcp_url: None,
            browser_call_timeout_seconds: None,
            browser_auto_disconnect_enabled: None,
            browser_idle_timeout_seconds: None,
            browser_profile_dir_name: None,
            browser_extension_token: Zeroizing::new(String::new()),
            browser_clear_extension_token: false,
            github_local_first_guidance: None,
            github_local_git_transport_enabled: None,
            github_remote_source_mutations_enabled: None,
            github_commit_identity: None,
            gitlab_local_first_guidance: None,
            gitlab_local_git_transport_enabled: None,
            gitlab_remote_source_mutations_enabled: None,
            gitlab_commit_identity: None,
            reverse_idle_timeout_seconds: 900.0,
        }
    }
}
pub fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/settings", get(settings).put(update))
        .route(
            "/admin/api/settings/grafana",
            get(grafana).put(grafana_update),
        )
        .route("/admin/api/settings/signoz", get(signoz).put(signoz_update))
        .route("/admin/api/settings/cleanup-logs", post(cleanup))
}
async fn settings(State(s): State<AdminState>) -> Result<Json<Settings>, ApiError> {
    Ok(Json(snapshot(&s).await?))
}
async fn update(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<Payload>,
) -> Result<Json<Settings>, ApiError> {
    let _guard = s.settings_lock.lock().await;
    let current = snapshot(&s).await?;
    if !input.expected_revision.is_empty() && input.expected_revision != current.revision {
        return Err(ApiError::conflict(
            "settings changed since they were loaded; reload before saving",
        ));
    }
    if !input.reverse_idle_timeout_seconds.is_finite()
        || !(0.0..=86400.0).contains(&input.reverse_idle_timeout_seconds)
        || input.expected_revision.len() > 64
        || input.browser_extension_token.len() > 4096
    {
        return Err(ApiError::bad("invalid settings bounds"));
    }
    let management = AuditPolicy {
        logging_enabled: input.logging_enabled,
        logging_capture_payloads: input.logging_capture_payloads,
        logging_retention_days: input.logging_retention_days,
        logging_max_records: input.logging_max_records,
        maintenance_interval_minutes: input.maintenance_interval_minutes,
    };
    let terminal = TerminalPolicy {
        max_concurrent_processes: input
            .terminal_max_concurrent_processes
            .unwrap_or(current.terminal.max_concurrent_processes),
        max_exec_timeout_seconds: input.terminal_max_exec_timeout_seconds,
        max_job_runtime_seconds: input.terminal_max_job_runtime_seconds,
    };
    let browser = BrowserPolicy {
        external_enabled: input
            .browser_external_enabled
            .unwrap_or(current.browser.external_enabled),
        external_mcp_url: input
            .browser_external_mcp_url
            .unwrap_or_else(|| current.browser.external_mcp_url.clone()),
        call_timeout_seconds: input
            .browser_call_timeout_seconds
            .unwrap_or(current.browser.call_timeout_seconds),
        auto_disconnect_enabled: input
            .browser_auto_disconnect_enabled
            .unwrap_or(current.browser.auto_disconnect_enabled),
        idle_timeout_seconds: input
            .browser_idle_timeout_seconds
            .unwrap_or(current.browser.idle_timeout_seconds),
        profile_dir_name: input
            .browser_profile_dir_name
            .unwrap_or_else(|| current.browser.profile_dir_name.clone()),
        extension_token_configured: if input.browser_clear_extension_token {
            false
        } else if !input.browser_extension_token.trim().is_empty() {
            true
        } else {
            current.browser.extension_token_configured
        },
    }
    .normalized()?;
    management.validate()?;
    terminal.validate()?;
    let token = input.browser_extension_token.trim();
    if !token.is_empty() && input.browser_clear_extension_token {
        return Err(ApiError::bad(
            "cannot set and clear external browser extension token together",
        ));
    }
    let github = GitPolicy {
        local_first_guidance: input
            .github_local_first_guidance
            .unwrap_or(current.github.local_first_guidance),
        local_git_transport_enabled: input
            .github_local_git_transport_enabled
            .unwrap_or(current.github.local_git_transport_enabled),
        remote_source_mutations_enabled: input
            .github_remote_source_mutations_enabled
            .unwrap_or(current.github.remote_source_mutations_enabled),
        commit_identity: input
            .github_commit_identity
            .unwrap_or_else(|| current.github.commit_identity.clone())
            .normalized()?,
    };
    let gitlab = GitPolicy {
        local_first_guidance: input
            .gitlab_local_first_guidance
            .unwrap_or(current.gitlab.local_first_guidance),
        local_git_transport_enabled: input
            .gitlab_local_git_transport_enabled
            .unwrap_or(current.gitlab.local_git_transport_enabled),
        remote_source_mutations_enabled: input
            .gitlab_remote_source_mutations_enabled
            .unwrap_or(current.gitlab.remote_source_mutations_enabled),
        commit_identity: input
            .gitlab_commit_identity
            .unwrap_or_else(|| current.gitlab.commit_identity.clone())
            .normalized()?,
    };
    // Validate all local fields before issuing the independent provider mutation.
    let analysis = reverse(&s, Some(input.reverse_idle_timeout_seconds)).await?;
    let p = &s.core.policies;
    let management = p.set_audit(management).await?;
    let terminal = if s.owners.is_some() && s.hands.connected("server").await {
        let old = crate::server_admin::read(&s.core.token).await?;
        if old.policy == terminal {
            old.policy
        } else {
            crate::server_admin::update(
                &s.core.token,
                crate::server_admin::Revisioned {
                    revision: old.revision,
                    policy: terminal,
                },
            )
            .await?
            .policy
        }
    } else if s.owners.is_some() {
        // Do not write a legacy Panel policy while its owner is unavailable:
        // that write would be invisible to the Hand on recovery.
        if terminal != current.terminal {
            return Err(ApiError::unavailable());
        }
        current.terminal.clone()
    } else {
        s.core.events.terminal_policy(p, Some(terminal)).await?
    };
    let browser = if s.owners.is_some() {
        let mut config = crate::playwright_admin::read(&s.core.token).await?;
        let policy = if config.external_runtime_policy.as_ref() == Some(&browser) {
            browser
        } else {
            // Do not change the separate endpoint selected for named managed
            // sessions while editing the unnamed External connector.
            config.external_runtime_policy = Some(browser);
            // Existing owner revision is enforced by Playwright's CAS update.
            crate::playwright_admin::update(&s.core.token, config)
                .await?
                .external_runtime_policy
                .ok_or_else(ApiError::unavailable)?
        };
        // The launcher token is administrative legacy state, never read by
        // Playwright's runtime policy client. Keep its ciphertext intact while
        // the launcher and secret migration are separately retired.
        if !token.is_empty() || input.browser_clear_extension_token {
            p.set_browser(
                policy.clone(),
                (!token.is_empty()).then_some(token),
                input.browser_clear_extension_token,
            )
            .await?;
        }
        policy
    } else {
        p.set_browser(
            browser,
            (!token.is_empty()).then_some(token),
            input.browser_clear_extension_token,
        )
        .await?
    };
    let (github, gitlab) = if let Some(owners) = &s.owners {
        if github.commit_identity != current.github.commit_identity
            || gitlab.commit_identity != current.gitlab.commit_identity
        {
            return Err(ApiError::validation(
                "configure Git commit identity on the selected account",
            ));
        }
        let github_old = owners.github.git_policy().await?;
        let github_new = if (
            github_old.local_first_guidance,
            github_old.local_git_transport_enabled,
            github_old.remote_source_mutations_enabled,
        ) != (
            github.local_first_guidance,
            github.local_git_transport_enabled,
            github.remote_source_mutations_enabled,
        ) {
            let next = GitRuntimePolicy {
                revision: github_old.revision + 1,
                local_first_guidance: github.local_first_guidance,
                local_git_transport_enabled: github.local_git_transport_enabled,
                remote_source_mutations_enabled: github.remote_source_mutations_enabled,
            };
            owners
                .github
                .update_git_policy(github_old.revision, &next)
                .await?
        } else {
            github_old
        };
        let gitlab_old = owners.gitlab.git_policy().await?;
        let gitlab_new = if (
            gitlab_old.local_first_guidance,
            gitlab_old.local_git_transport_enabled,
            gitlab_old.remote_source_mutations_enabled,
        ) != (
            gitlab.local_first_guidance,
            gitlab.local_git_transport_enabled,
            gitlab.remote_source_mutations_enabled,
        ) {
            let next = GitRuntimePolicy {
                revision: gitlab_old.revision + 1,
                local_first_guidance: gitlab.local_first_guidance,
                local_git_transport_enabled: gitlab.local_git_transport_enabled,
                remote_source_mutations_enabled: gitlab.remote_source_mutations_enabled,
            };
            owners
                .gitlab
                .update_git_policy(gitlab_old.revision, &next)
                .await?
        } else {
            gitlab_old
        };
        (git_projection(github_new), git_projection(gitlab_new))
    } else {
        tokio::try_join!(
            p.set_git(GitProvider::Github, github),
            p.set_git(GitProvider::Gitlab, gitlab)
        )?
    };
    let removed = s.core.audit.cleanup().await?;
    if removed > 0 {
        s.publish("mcp.calls", "retention_applied", json!({"removed":removed}))
            .await;
    }
    if (browser != current.browser || !token.is_empty() || input.browser_clear_extension_token)
        && s.hands
            .call("browser", "browser_external_disconnect", json!({}))
            .await
            .is_err()
    {
        s.publish(
            "browser.runtime",
            "external.policy_disconnect_failed",
            json!({"error":"browser disconnect failed"}),
        )
        .await;
    }
    let mut result = Settings {
        management,
        terminal,
        browser,
        github,
        gitlab,
        analysis,
        analysis_error: String::new(),
        revision: String::new(),
    };
    result.revision = result.revision();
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
fn signoz_projection(p: SignozRuntimePolicy) -> Result<SignozPolicy, ApiError> {
    serde_json::from_value(serde_json::to_value(p).map_err(|_| ApiError::unavailable())?)
        .map_err(|_| ApiError::unavailable())
}
async fn signoz(State(s): State<AdminState>) -> Result<Json<SignozPolicy>, ApiError> {
    if let Some(owners) = &s.owners {
        return Ok(Json(signoz_projection(
            owners.signoz.signoz_policy().await?,
        )?));
    }
    Ok(Json(s.core.policies.signoz().await?))
}
async fn signoz_update(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<SignozPolicy>,
) -> Result<Json<SignozPolicy>, ApiError> {
    let p = p.normalized()?;
    if let Some(owners) = &s.owners {
        let accounts = owners.signoz.list().await?;
        if p.grants.iter().any(|g| {
            !accounts
                .iter()
                .any(|a| a.enabled && a.id == g.account_id && a.updated_at == g.account_revision)
        }) {
            return Err(ApiError::conflict(
                "SigNoz account changed or disabled; reload",
            ));
        }
        let mut next: SignozRuntimePolicy =
            serde_json::from_value(serde_json::to_value(&p).map_err(|_| ApiError::unavailable())?)
                .map_err(|_| ApiError::validation("invalid SigNoz grants"))?;
        next.revision += 1;
        let updated = owners
            .signoz
            .update_signoz_policy(p.revision, &next)
            .await?;
        return Ok(Json(signoz_projection(updated)?));
    }
    let accounts = s
        .core
        .accounts
        .list(Some(crate::accounts::Provider::Signoz))
        .await?;
    if p.grants.iter().any(|g| {
        !accounts
            .accounts
            .iter()
            .any(|a| a.enabled && a.id == g.account_id && a.updated_at == g.account_revision)
    }) {
        return Err(ApiError::conflict(
            "SigNoz account changed or disabled; reload",
        ));
    }
    Ok(Json(s.core.policies.set_signoz(p).await?))
}
async fn cleanup(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let removed = s.core.audit.cleanup().await?;
    let result = json!({"removed":removed});
    s.publish(
        "management.events",
        "calls.retention_applied",
        result.clone(),
    )
    .await;
    if removed > 0 {
        s.publish("mcp.calls", "retention_applied", result.clone())
            .await;
    }
    Ok(Json(result))
}
