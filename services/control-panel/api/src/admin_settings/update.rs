use super::*;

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

pub(super) async fn update(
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
