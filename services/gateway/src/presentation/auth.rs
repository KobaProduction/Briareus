//! Gateway-owned external OIDC verification and protected-resource metadata.
use crate::config::{IdentityConfig, VerificationStrategy};
use crate::{domain::PublicOrigin, infrastructure::telemetry::GatewayTelemetry};
use axum::http::{HeaderMap, StatusCode, header};
use briareus_oidc_verifier_rs::{
    ExternalTokenVerifier, IntrospectionVerifier, JwtTokenVerifier, RolesFormat, TokenError,
    VerifiedPrincipal,
};
use serde::Serialize;

#[derive(Clone)]
pub struct GatewayAuth {
    pub verifier: Option<ExternalTokenVerifier>,
    public_origin: Option<PublicOrigin>,
    issuer: Option<String>,
    audience: Option<String>,
    project_audiences: bool,
    scopes: Vec<String>,
    telemetry: GatewayTelemetry,
}

#[derive(Serialize)]
pub(crate) struct ProtectedResourceMetadata {
    resource: String,
    authorization_servers: Vec<String>,
    scopes_supported: Vec<String>,
    bearer_methods_supported: [&'static str; 1],
    resource_name: String,
}

impl GatewayAuth {
    pub fn new(config: Option<IdentityConfig>) -> anyhow::Result<Self> {
        let Some(config) = config else {
            return Ok(Self {
                verifier: None,
                public_origin: None,
                issuer: None,
                audience: None,
                project_audiences: false,
                scopes: Vec::new(),
                telemetry: GatewayTelemetry::default(),
            }); // Only the isolated test mode may omit OIDC.
        };
        let settings = config.settings;
        let issuer = settings.issuer.clone();
        let audience = settings.audience.clone();
        let project_audiences = matches!(settings.roles_format, RolesFormat::OrganizationGrants);
        let mut scopes: Vec<String> = ["openid", "profile", "email", "offline_access"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        if project_audiences {
            scopes.push("urn:zitadel:iam:org:projects:roles".into());
            scopes.push(format!("urn:zitadel:iam:org:project:id:{audience}:aud"));
        }
        let verifier = match config.strategy {
            VerificationStrategy::Jwt => {
                ExternalTokenVerifier::Jwt(JwtTokenVerifier::new(settings)?)
            }
            VerificationStrategy::Introspection(credential) => {
                ExternalTokenVerifier::Introspection(IntrospectionVerifier::new(
                    settings, credential,
                )?)
            }
        };
        Ok(Self {
            verifier: Some(verifier),
            public_origin: Some(config.origin),
            issuer: Some(issuer),
            audience: Some(audience),
            project_audiences,
            scopes,
            telemetry: GatewayTelemetry::default(),
        })
    }

    pub(crate) fn with_telemetry(mut self, telemetry: GatewayTelemetry) -> Self {
        self.telemetry = telemetry;
        self
    }

    pub(crate) async fn verify_token(&self, token: &str) -> Result<VerifiedPrincipal, TokenError> {
        let Some(verifier) = self.verifier.as_ref() else {
            return Err(TokenError {
                reason: "invalid_token",
            });
        };
        verifier.verify(token).await.inspect_err(|error| {
            self.telemetry
                .record_token_verification_failure(error.reason);
        })
    }

    pub(crate) fn token_failure_status(&self, error: &TokenError) -> StatusCode {
        match error.reason {
            "provider_unavailable"
            | "discovery_failed"
            | "introspection_failed"
            | "invalid_machine_credential" => StatusCode::SERVICE_UNAVAILABLE,
            "missing_grant" => StatusCode::FORBIDDEN,
            _ => StatusCode::UNAUTHORIZED,
        }
    }
}

/// A public request must carry one unambiguous bearer credential.
pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer")
        || token.is_empty()
        || token.len() > 16384
        || token.bytes().any(|b| b.is_ascii_whitespace() || b == b',')
    {
        return None;
    }
    Some(token)
}

impl GatewayAuth {
    /// Exact MCP Host/Origin policy derived from the public URL.
    pub fn validate_mcp_headers(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        let Some(host) = self.public_origin.as_ref().map(PublicOrigin::host) else {
            // Loopback-only test without OAuth has no public resource URL.
            // The route will still fail closed with 401 for every bearer.
            return Ok(());
        };
        let mut hosts = headers.get_all(header::HOST).iter();
        if hosts.next().and_then(|v| v.to_str().ok()) != Some(host) || hosts.next().is_some() {
            return Err(StatusCode::MISDIRECTED_REQUEST);
        }
        let mut origins = headers.get_all(header::ORIGIN).iter();
        if let Some(value) = origins.next()
            && value.to_str().ok() != self.public_origin.as_ref().map(PublicOrigin::url)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if origins.next().is_some() {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }

    pub fn issuer(&self) -> Option<&str> {
        self.issuer.as_deref()
    }

    pub fn audience(&self) -> Option<&str> {
        self.audience.as_deref()
    }

    pub fn browser_project_audience(&self) -> Option<&str> {
        self.audience.as_deref().filter(|_| self.project_audiences)
    }

    pub fn scopes(&self) -> Vec<String> {
        self.scopes.clone()
    }

    pub fn public_host(&self) -> Option<&str> {
        self.public_origin.as_ref().map(PublicOrigin::host)
    }

    pub fn public_origin(&self) -> Option<&str> {
        self.public_origin.as_ref().map(PublicOrigin::url)
    }

    pub fn challenge(
        &self,
        service: &briareus_service_discovery_rs::ServiceIdentity,
        invalid_token: bool,
    ) -> Option<String> {
        let base = self.public_origin()?;
        let metadata = format!(
            "{base}/.well-known/oauth-protected-resource{}",
            service.mcp_path()
        );
        let error = if invalid_token {
            ", error=\"invalid_token\""
        } else {
            ""
        };
        Some(format!(
            "Bearer scope=\"{}\", resource_metadata=\"{metadata}\"{error}",
            self.scopes.join(" ")
        ))
    }

    pub fn resource_metadata(
        &self,
        service: &briareus_service_discovery_rs::ServiceIdentity,
    ) -> Option<ProtectedResourceMetadata> {
        let base = self.public_origin()?;
        let issuer = self.issuer.as_ref()?;
        Some(ProtectedResourceMetadata {
            resource: format!("{base}{}", service.mcp_path()),
            authorization_servers: vec![issuer.clone()],
            scopes_supported: self.scopes.clone(),
            bearer_methods_supported: ["header"],
            resource_name: format!("Briareus {}", service.name),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_outage_is_distinct_from_rejected_bearer() {
        let auth = GatewayAuth::new(None).unwrap();
        for reason in [
            "provider_unavailable",
            "discovery_failed",
            "introspection_failed",
            "invalid_machine_credential",
        ] {
            assert_eq!(
                auth.token_failure_status(&TokenError { reason }),
                StatusCode::SERVICE_UNAVAILABLE,
                "{reason}"
            );
        }
        assert_eq!(
            auth.token_failure_status(&TokenError {
                reason: "missing_grant",
            }),
            StatusCode::FORBIDDEN
        );
        for reason in [
            "invalid_token",
            "expired",
            "invalid_signature",
            "invalid_issuer",
        ] {
            assert_eq!(
                auth.token_failure_status(&TokenError { reason }),
                StatusCode::UNAUTHORIZED,
                "{reason}"
            );
        }
    }
}
