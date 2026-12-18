use briareus_hand_core::HandError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    GitHub,
    GitLab,
}

impl Provider {
    pub const fn id(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
        }
    }
    pub const fn create_tool(self) -> &'static str {
        match self {
            Self::GitHub => "create_repository",
            Self::GitLab => "create_project",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForkInput {
    pub account_id: String,
    pub repository: String,
    pub namespace: String,
    pub name: String,
}

/// Exact validated source and destination; no implicit account/namespace fallback.
#[derive(Debug)]
pub struct ForkTarget {
    source: String,
    namespace: String,
    name: String,
}

fn invalid(message: &str) -> HandError {
    HandError::Invalid(message.to_owned())
}

fn invalid_account_id() -> HandError {
    invalid("account_id is required (max 256 characters)")
}

pub(crate) fn slug(value: &str, underscore_first: bool) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(|c| c.is_ascii_alphanumeric() || (underscore_first && *c == b'_'))
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

pub(crate) fn github_owner(value: &str) -> bool {
    value.len() <= 39
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

pub(crate) fn github_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn invalid_fork_destination() -> HandError {
    invalid("invalid source repository or explicit fork destination")
}

fn valid_fork_destination(provider: Provider, source: &str, namespace: &str, name: &str) -> bool {
    match provider {
        Provider::GitHub => {
            source
                .split_once('/')
                .is_some_and(|(owner, repo)| github_owner(owner) && github_name(repo))
                && github_owner(namespace)
                && github_name(name)
        }
        Provider::GitLab => {
            let valid_source = source.parse::<u64>().is_ok_and(|id| id > 0)
                || (source.contains('/') && source.split('/').all(|part| slug(part, true)));
            valid_source
                && namespace.split('/').all(|part| slug(part, true))
                && slug(name, false)
                && !name.ends_with(['.', '-'])
        }
    }
}

impl ForkTarget {
    pub fn parse(provider: Provider, input: &ForkInput) -> Result<Self, HandError> {
        if input.account_id.is_empty() || input.account_id.len() > 256 {
            return Err(invalid_account_id());
        }
        let source = input.repository.trim();
        let namespace = input.namespace.trim();
        let name = input.name.trim();
        if !valid_fork_destination(provider, source, namespace, name) {
            return Err(invalid_fork_destination());
        }
        if source.eq_ignore_ascii_case(&format!("{namespace}/{name}")) {
            return Err(invalid("fork destination must differ from source"));
        }
        Ok(Self {
            source: source.into(),
            namespace: namespace.into(),
            name: name.into(),
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }
    pub fn namespace(&self) -> &str {
        &self.namespace
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn destination(&self) -> String {
        format!("{}/{}", self.namespace, self.name)
    }
}

/// Keep native provider result fields without erasing their distinct readiness semantics.
#[derive(Debug, Serialize)]
pub struct AcceptedFork {
    pub accepted: bool,
    pub ready: bool,
    pub account_id: String,
    pub source: String,
    pub repository: String,
    pub id: u64,
    pub url: Option<String>,
    pub message: &'static str,
}

/// Provider fields from a fork acceptance response.
pub struct ForkAcceptance {
    pub repository: String,
    pub id: u64,
    pub url: Option<String>,
    pub ready: bool,
    pub message: &'static str,
}

impl AcceptedFork {
    pub fn new(
        target: &ForkTarget,
        account_id: &str,
        response: ForkAcceptance,
    ) -> Result<Self, HandError> {
        if response.id == 0
            || !response
                .repository
                .eq_ignore_ascii_case(&target.destination())
        {
            return Err(HandError::InvalidResponse);
        }
        Ok(Self::from_response(target, account_id, response))
    }

    fn from_response(target: &ForkTarget, account_id: &str, response: ForkAcceptance) -> Self {
        Self {
            accepted: true,
            ready: response.ready,
            account_id: account_id.into(),
            source: target.source().into(),
            repository: response.repository,
            id: response.id,
            url: response.url,
            message: response.message,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ForkResult {
    GitHub {
        #[serde(flatten)]
        fork: AcceptedFork,
        private: bool,
    },
    GitLab {
        #[serde(flatten)]
        fork: AcceptedFork,
        visibility: String,
        import_status: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    fn input(source: &str, namespace: &str, name: &str) -> ForkInput {
        ForkInput {
            account_id: "fixture".into(),
            repository: source.into(),
            namespace: namespace.into(),
            name: name.into(),
        }
    }

    #[test]
    fn exact_provider_paths_and_same_destination_guard() {
        assert!(ForkTarget::parse(Provider::GitHub, &input("owner/repo", "team", "copy")).is_ok());
        assert!(
            ForkTarget::parse(Provider::GitHub, &input("owner/repo", "OWNER", "REPO")).is_err()
        );
        for source in ["owner/../repo", "owner/..", "owner/repo/extra"] {
            assert!(ForkTarget::parse(Provider::GitHub, &input(source, "team", "copy")).is_err());
        }
        assert!(
            ForkTarget::parse(
                Provider::GitLab,
                &input("team/sub/repo", "team/sub", "copy")
            )
            .is_ok()
        );
        assert!(ForkTarget::parse(Provider::GitLab, &input("42", "team/sub", "copy")).is_ok());
        for namespace in ["team/../other", "team//other", "/team", "team/"] {
            assert!(ForkTarget::parse(Provider::GitLab, &input("42", namespace, "copy")).is_err());
        }
    }
}
