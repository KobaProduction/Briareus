//! Validated Panel administration policy models; enforcing Hands own runtime rules.
mod store;
pub use store::Policies;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("invalid runtime policy: {0}")]
    Invalid(&'static str),
    #[error("runtime policy unavailable")]
    Storage,
    #[error("runtime policy revision changed")]
    Conflict,
}
fn require(valid: bool, field: &'static str) -> Result<(), PolicyError> {
    if valid {
        Ok(())
    } else {
        Err(PolicyError::Invalid(field))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TerminalPolicy {
    pub max_concurrent_processes: i32,
    pub max_exec_timeout_seconds: i32,
    pub max_job_runtime_seconds: i32,
}
impl Default for TerminalPolicy {
    fn default() -> Self {
        Self {
            max_concurrent_processes: 16,
            max_exec_timeout_seconds: 21600,
            max_job_runtime_seconds: 43200,
        }
    }
}
impl TerminalPolicy {
    pub(crate) fn validate(&self) -> Result<(), PolicyError> {
        require(
            (1..=256).contains(&self.max_concurrent_processes),
            "max_concurrent_processes",
        )?;
        require(
            (1..=86400).contains(&self.max_exec_timeout_seconds),
            "max_exec_timeout_seconds",
        )?;
        require(
            (1..=604800).contains(&self.max_job_runtime_seconds),
            "max_job_runtime_seconds",
        )
    }
}

/// Empty pair selects the authenticated provider's default commit identity.
/// A configured pair changes only local commit metadata, never credentials.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CommitIdentity {
    pub name: String,
    pub email: String,
}
impl CommitIdentity {
    pub(crate) fn normalized(mut self) -> Result<Self, PolicyError> {
        self.name = self.name.trim().to_owned();
        self.email = self.email.trim().to_owned();
        let safe =
            |s: &str| !s.is_empty() && !s.chars().any(|c| c.is_control() || matches!(c, '<' | '>'));
        let valid_email = !self.email.chars().any(char::is_whitespace)
            && self.email.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && !domain.is_empty() && !domain.contains('@')
            });
        require(
            (self.name.is_empty() && self.email.is_empty())
                || (safe(&self.name)
                    && safe(&self.email)
                    && valid_email
                    && self.name.len() <= 256
                    && self.email.len() <= 320),
            "commit identity requires both a valid name and email, or two empty fields",
        )?;
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GitPolicy {
    pub local_first_guidance: bool,
    pub local_git_transport_enabled: bool,
    pub remote_source_mutations_enabled: bool,
    #[serde(default)]
    pub commit_identity: CommitIdentity,
}
impl Default for GitPolicy {
    fn default() -> Self {
        Self {
            local_first_guidance: true,
            local_git_transport_enabled: true,
            remote_source_mutations_enabled: false,
            commit_identity: CommitIdentity::default(),
        }
    }
}
#[derive(Clone, Copy)]
pub enum GitProvider {
    Github,
    Gitlab,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignozGrant {
    pub account_id: String,
    pub account_revision: String,
    pub test_notifications_enabled: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignozPolicy {
    pub grants: Vec<SignozGrant>,
    pub revision: i32,
}
impl SignozPolicy {
    fn validate_grants(&self) -> Result<(), PolicyError> {
        require(self.grants.len() <= 256, "too many SigNoz grants")?;
        require(
            self.grants.iter().all(|grant| {
                !grant.account_id.is_empty()
                    && grant.account_id.len() <= 256
                    && !grant.account_revision.is_empty()
                    && grant.account_revision.len() <= 128
            }),
            "invalid SigNoz grant",
        )
    }

    pub(crate) fn normalized(mut self) -> Result<Self, PolicyError> {
        require(self.revision >= 1 && self.revision < i32::MAX, "revision")?;
        self.validate_grants()?;
        self.grants.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        require(
            !self
                .grants
                .windows(2)
                .any(|pair| pair[0].account_id == pair[1].account_id),
            "duplicate SigNoz account",
        )?;
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BrowserPolicy {
    pub external_enabled: bool,
    pub external_mcp_url: String,
    pub call_timeout_seconds: i32,
    pub auto_disconnect_enabled: bool,
    pub idle_timeout_seconds: i32,
    pub profile_dir_name: String,
    pub extension_token_configured: bool,
}
impl Default for BrowserPolicy {
    fn default() -> Self {
        Self {
            external_enabled: false,
            external_mcp_url: String::new(),
            call_timeout_seconds: 300,
            auto_disconnect_enabled: false,
            idle_timeout_seconds: 300,
            profile_dir_name: "Default".into(),
            extension_token_configured: false,
        }
    }
}
impl BrowserPolicy {
    fn validate_limits(&self) -> Result<(), PolicyError> {
        require(
            (1..=1800).contains(&self.call_timeout_seconds),
            "call_timeout_seconds",
        )?;
        require(
            (30..=86400).contains(&self.idle_timeout_seconds),
            "idle_timeout_seconds",
        )?;
        require(
            !self.profile_dir_name.is_empty() && self.profile_dir_name.chars().count() <= 128,
            "profile_dir_name",
        )
    }

    fn normalize_fields(&mut self) {
        self.profile_dir_name = self.profile_dir_name.trim().to_owned();
        if self.profile_dir_name.is_empty() {
            self.profile_dir_name = "Default".into();
        }
        self.external_mcp_url = self.external_mcp_url.trim().into();
    }

    fn validate_external_url(&self) -> Result<(), PolicyError> {
        require(self.external_mcp_url.len() <= 2048, "external_mcp_url")?;
        if self.external_mcp_url.is_empty() {
            return require(!self.external_enabled, "external browser MCP URL required");
        }
        let url = url::Url::parse(&self.external_mcp_url)
            .map_err(|_| PolicyError::Invalid("external_mcp_url"))?;
        require(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && !url.authority().contains('@')
                && url.fragment().is_none(),
            "external_mcp_url",
        )
    }

    pub(crate) fn normalized(mut self) -> Result<Self, PolicyError> {
        self.validate_limits()?;
        self.normalize_fields();
        self.validate_external_url()?;
        Ok(self)
    }
}

#[derive(Serialize)]
pub struct BrowserLauncherPolicy {
    #[serde(flatten)]
    pub policy: BrowserPolicy,
    pub extension_token: Zeroizing<String>,
}

// Both database engines use positional $NNN binds. The statements are
// compile-time literals; only values are supplied by callers.
