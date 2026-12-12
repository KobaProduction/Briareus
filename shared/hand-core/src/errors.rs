use thiserror::Error;

/// Safe, bounded descriptions; never include provider bodies, bearer tokens or URLs.
#[derive(Debug, Error, Clone)]
pub enum HandError {
    #[error("invalid arguments: {0}")]
    Invalid(String),
    #[error("provider account not found or disabled")]
    AccountUnavailable,
    #[error("provider authentication was rejected (HTTP 401)")]
    Unauthorized,
    #[error("provider access denied (HTTP 403); verify account permissions and resource scope")]
    Forbidden,
    #[error("upstream request failed with HTTP {0}")]
    UpstreamStatus(u16),
    #[error("upstream request failed or timed out")]
    Transport,
    #[error("upstream returned an invalid or oversized JSON response")]
    InvalidResponse,
    #[error("invalid provider URL or TLS configuration")]
    Configuration,
    #[error("Control Panel service token is required")]
    MissingToken,
    /// A known response to a caller-selected provider resource or credential.
    /// The original safe error and status remain visible to the caller.
    #[error("{cause}")]
    ProviderRejected { cause: Box<HandError> },
    /// A local/dependency failure with a fixed, non-secret diagnostic.
    #[error("{0}")]
    Runtime(&'static str),
    #[error("local Git {reason} (exit {code:?})")]
    GitRuntime {
        reason: &'static str,
        code: Option<i32>,
    },
    /// Fixed provider operation phase and allowlisted response observations.
    /// Never populate diagnostics with a raw upstream body or request URL.
    #[error("{phase}: {cause}{diagnostics}; {hint}")]
    Provisioning {
        phase: &'static str,
        cause: Box<HandError>,
        diagnostics: String,
        hint: &'static str,
    },
}

impl HandError {
    pub fn root_cause(&self) -> &Self {
        match self {
            Self::Provisioning { cause, .. } | Self::ProviderRejected { cause } => {
                cause.root_cause()
            }
            error => error,
        }
    }

    /// Opt in only at a known user-selected provider operation. Never use
    /// for internal service auth, unclassified validation failures or writes
    /// whose outcome is uncertain. Transport/5xx/unknown failures stay errors.
    pub fn provider_rejection(self) -> Self {
        match self {
            Self::Unauthorized | Self::Forbidden | Self::UpstreamStatus(404) => {
                Self::ProviderRejected {
                    cause: Box::new(self),
                }
            }
            error => error,
        }
    }

    /// Resource lookup on a known provider endpoint. A generic HTTP 403 can
    /// be throttling or configuration, so it remains an error here.
    pub fn resource_rejection(self) -> Self {
        match self {
            Self::UpstreamStatus(404) => self.provider_rejection(),
            error => error,
        }
    }

    /// The selected external credential was rejected. Never apply this to
    /// the internal Control Panel service-token exchange.
    pub fn credential_rejection(self) -> Self {
        match self {
            Self::Unauthorized => self.provider_rejection(),
            error => error,
        }
    }

    pub fn is_caller_rejection(&self) -> bool {
        match self {
            Self::Invalid(_) => true,
            Self::ProviderRejected { cause } => matches!(
                cause.root_cause(),
                Self::Unauthorized | Self::Forbidden | Self::UpstreamStatus(404)
            ),
            Self::Provisioning { cause, .. } => cause.is_caller_rejection(),
            _ => false,
        }
    }

    pub fn at_provisioning_phase(self, phase: &'static str, hint: &'static str) -> Self {
        self.with_provisioning_observation(phase, hint, String::new())
    }

    pub(crate) fn with_provisioning_observation(
        self,
        phase: &'static str,
        hint: &'static str,
        diagnostics: String,
    ) -> Self {
        if matches!(self, Self::Provisioning { .. }) {
            return self;
        }
        Self::Provisioning {
            phase,
            cause: Box::new(self),
            diagnostics,
            hint,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_provider_failures_are_not_caller_rejections() {
        for error in [
            HandError::UpstreamStatus(400),
            HandError::UpstreamStatus(301),
            HandError::UpstreamStatus(429),
            HandError::UpstreamStatus(503),
            HandError::Transport,
            HandError::InvalidResponse,
            HandError::Configuration,
            HandError::MissingToken,
            HandError::Runtime("local failure"),
        ] {
            assert!(!error.provider_rejection().is_caller_rejection());
        }
        assert!(HandError::Invalid("bad request".into()).is_caller_rejection());
    }

    #[test]
    fn only_explicit_provider_rejections_are_expected() {
        for original in [
            HandError::Unauthorized,
            HandError::Forbidden,
            HandError::UpstreamStatus(404),
        ] {
            let message = original.to_string();
            assert!(!original.is_caller_rejection());
            let rejected = original.provider_rejection();
            assert!(rejected.is_caller_rejection());
            assert_eq!(rejected.to_string(), message);
            assert!(!rejected.root_cause().is_caller_rejection());
            assert!(
                rejected
                    .at_provisioning_phase("lookup", "review access")
                    .is_caller_rejection()
            );
        }
    }
}
