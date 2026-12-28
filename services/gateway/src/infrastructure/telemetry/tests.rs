use super::*;

#[test]
fn oidc_caller_rejections_are_warnings_and_provider_failures_are_errors() {
    for code in [
        "accessDenied",
        "loginRequired",
        "interactionRequired",
        "callback",
    ] {
        assert!(matches!(
            oidc_failure_severity(code),
            DiagnosticSeverity::Warning
        ));
    }
    for code in ["providerUnavailable", "verificationFailed"] {
        assert!(matches!(
            oidc_failure_severity(code),
            DiagnosticSeverity::Error
        ));
    }
}

#[test]
fn token_provider_outages_are_diagnostics() {
    for reason in [
        "provider_unavailable",
        "discovery_failed",
        "introspection_failed",
        "invalid_machine_credential",
    ] {
        assert!(matches!(
            token_failure_severity(reason),
            Some(DiagnosticSeverity::Error)
        ));
    }
}

#[test]
fn token_rejections_do_not_log_provider_failures() {
    for reason in [
        "invalid_token",
        "invalid_claims",
        "invalid_signature",
        "invalid_issuer",
        "expired",
    ] {
        assert!(token_failure_severity(reason).is_none());
    }
}
