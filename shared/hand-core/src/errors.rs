use thiserror::Error;

/// Safe, bounded descriptions; never include provider bodies, bearer tokens or URLs.
#[derive(Debug, Error)]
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
            Self::Provisioning { cause, .. } => cause.root_cause(),
            error => error,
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
