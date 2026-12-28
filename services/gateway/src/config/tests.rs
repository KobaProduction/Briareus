use super::*;
use std::net::Ipv4Addr;

fn test_environment() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("GATEWAY_TEST_MODE", "true"),
        ("BRIAREUS_NODE_ID", "test"),
        ("CONTROL_PANEL_URL", "http://127.0.0.1:1"),
        ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:2"),
        ("OIDC_ISSUER_URL", "http://127.0.0.1:3"),
        ("OIDC_AUDIENCE", "project"),
        ("SERVICE_URL_GATEWAY", "http://127.0.0.1:4"),
        ("GATEWAY_WS_MAX_MESSAGE_BYTES", "4096"),
    ])
}

fn config_for_test_env(env: &BTreeMap<&str, &str>) -> anyhow::Result<GatewayConfig> {
    GatewayConfig::from_input(&[], |key| env.get(key).map(|value| (*value).to_owned()))
}

#[test]
fn typed_configuration_is_independent_of_process_environment() {
    let config = config_for_test_env(&test_environment()).unwrap();
    assert_eq!(config.runtime.mode, GatewayMode::Test);
    assert_eq!(config.websocket_max_bytes, 4096);
    assert!(matches!(
        config.identity.unwrap().strategy,
        VerificationStrategy::Jwt
    ));
    assert!(config.directory.discovery.is_none());
}

#[test]
fn test_configuration_rejects_retired_or_missing_public_origin() {
    let mut env = test_environment();
    env.remove("SERVICE_URL_GATEWAY");
    env.insert("MCP_PUBLIC_BASE_URL", "http://127.0.0.1:4");
    assert!(config_for_test_env(&env).is_err());
    env.insert("SERVICE_URL_GATEWAY", "");
    assert!(config_for_test_env(&env).is_err());
}

#[test]
fn test_configuration_validates_transport_limits_and_verification_mode() {
    let mut env = test_environment();
    env.insert("GATEWAY_WS_MAX_MESSAGE_BYTES", "1");
    assert!(config_for_test_env(&env).is_err());
    env.insert("GATEWAY_WS_MAX_MESSAGE_BYTES", "4096");
    env.insert("OIDC_TOKEN_VERIFICATION", "unsupported");
    assert!(config_for_test_env(&env).is_err());
}

fn basic_runtime_environment() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([("GATEWAY_TEST_MODE", "true"), ("BRIAREUS_NODE_ID", "test")])
}

fn runtime_for_test_env(env: &BTreeMap<&str, &str>) -> anyhow::Result<RuntimeConfig> {
    RuntimeConfig::from_input(&[], &|name| env.get(name).map(|value| (*value).to_owned()))
}

#[test]
fn optional_panel_proxies_do_not_gate_local_gateway_startup() {
    let mut env = basic_runtime_environment();
    let without_panel = runtime_for_test_env(&env).unwrap();
    assert_eq!(without_panel.mode, GatewayMode::Test);
    assert!(without_panel.api.is_none());
    assert!(without_panel.ui.is_none());
    env.insert("CONTROL_PANEL_URL", "http://127.0.0.1:1");
    env.insert("CONTROL_PANEL_UI_URL", "http://127.0.0.1:2");
    let configured = runtime_for_test_env(&env).unwrap();
    assert_eq!(configured.api.as_deref(), Some("http://127.0.0.1:1"));
    assert_eq!(configured.ui.as_deref(), Some("http://127.0.0.1:2"));
    env.remove("CONTROL_PANEL_URL");
    let ui_only = runtime_for_test_env(&env).unwrap();
    assert!(ui_only.api.is_none());
    assert!(ui_only.ui.is_some());
}

#[test]
fn malformed_optional_panel_proxies_are_denied() {
    let mut env = basic_runtime_environment();
    for invalid in ["", " ", " http://127.0.0.1:1", "http://127.0.0.1:1 "] {
        env.insert("CONTROL_PANEL_URL", invalid);
        assert!(
            runtime_for_test_env(&env).is_err(),
            "accepted invalid Panel origin: {invalid:?}"
        );
    }
}

#[test]
fn revision_prefers_deployed_source() {
    assert_eq!(
        source_commit(|key| match key {
            "SOURCE_COMMIT" => Some("deployed-sha".into()),
            "BUILD_SHA" => Some("fixture-sha".into()),
            _ => None,
        }),
        "deployed-sha"
    );
    assert_eq!(
        source_commit(|key| (key == "BUILD_SHA").then(|| "fixture-sha".into())),
        "fixture-sha"
    );
    assert_eq!(source_commit(|_| None), "unknown");
}

fn requested_from_bits(bits: u8) -> RequestedMode {
    match bits {
        1 => RequestedMode::Test,
        2 => RequestedMode::LocalContainer,
        4 => RequestedMode::Public,
        _ => RequestedMode::Invalid,
    }
}

fn expected_mode(bits: u8, ip: IpAddr, ready: bool) -> Option<GatewayMode> {
    match bits {
        1 if ip.is_loopback() => Some(GatewayMode::Test),
        2 if ip.is_unspecified() && ready => Some(GatewayMode::LocalContainer),
        4 if ip.is_unspecified() && ready => Some(GatewayMode::Public),
        _ => None,
    }
}

#[test]
fn only_explicit_and_unmixed_modes_are_admitted() {
    for bits in 0..8 {
        for ip in [Ipv4Addr::LOCALHOST.into(), Ipv4Addr::UNSPECIFIED.into()] {
            for (discovery, oidc) in [(false, false), (false, true), (true, false), (true, true)] {
                let ready = discovery && oidc;
                assert_eq!(
                    configured_mode(requested_from_bits(bits), ip, ready).ok(),
                    expected_mode(bits, ip, ready)
                );
            }
        }
    }
}

#[test]
fn command_line_selects_explicit_modes() {
    assert_eq!(requested_mode(&[], true), RequestedMode::Test);
    assert_eq!(
        requested_mode(&["--local".into()], false),
        RequestedMode::LocalContainer
    );
    assert_eq!(
        requested_mode(&["--public".into()], false),
        RequestedMode::Public
    );
}

#[test]
fn command_line_rejects_missing_or_mixed_modes() {
    assert_eq!(requested_mode(&[], false), RequestedMode::Invalid);
    assert_eq!(
        requested_mode(&["--public".into()], true),
        RequestedMode::Invalid
    );
    assert_eq!(
        requested_mode(&["--local".into()], true),
        RequestedMode::Invalid
    );
    assert_eq!(
        requested_mode(&["--local".into(), "--public".into()], false),
        RequestedMode::Invalid
    );
}

fn public_config(read: impl Fn(&str) -> Option<String>) -> anyhow::Result<GatewayConfig> {
    GatewayConfig::from_input(&["--public".into()], |key| {
        read(key).or_else(|| {
            Some(
                match key {
                    "BIND_HOST" => "0.0.0.0",
                    "PORT" => "8000",
                    "BRIAREUS_NODE_ID" => "fixture-node",
                    _ => return None,
                }
                .to_owned(),
            )
        })
    })
}

fn public_fixture_value(key: &str, environment: &str) -> Option<String> {
    match key {
        "DEPLOYMENT_ENVIRONMENT" => Some(environment.to_owned()),
        "OIDC_ISSUER_URL" => Some("https://auth.example".into()),
        "SERVICE_URL_GATEWAY" => Some("https://gateway.example".into()),
        "VALKEY_URL" => Some("redis://valkey:6379/0".into()),
        "OIDC_CLIENT_ID" => Some("synthetic-public".into()),
        "OIDC_PROVISIONING_TOKEN"
        | "OIDC_AUDIENCE"
        | "BRIAREUS_SERVICE_TOKEN"
        | "VALKEY_PASSWORD" => Some("synthetic-value".into()),
        _ => None,
    }
}

#[test]
fn public_mode_preserves_existing_named_deployment_environments() {
    for label in ["production", "staging", "morshansk"] {
        let config = public_config(|key| public_fixture_value(key, label)).unwrap();
        assert!(config.runtime.api.is_none());
        assert!(config.runtime.ui.is_none());
        let discovery = config
            .directory
            .discovery
            .as_ref()
            .expect("public discovery");
        assert_eq!(discovery.environment, label);
        assert!(briareus_service_discovery_rs::DiscoveryReader::new(discovery).is_ok());
    }
}

#[test]
fn public_mode_rejects_invalid_environment_or_insecure_origin() {
    for label in ["", " morshansk"] {
        assert!(public_config(|key| public_fixture_value(key, label)).is_err());
    }
    assert!(
        public_config(|key| {
            if key == "SERVICE_URL_GATEWAY" {
                Some("http://gateway.example".into())
            } else {
                public_fixture_value(key, "morshansk")
            }
        })
        .is_err()
    );
}

#[test]
fn public_panel_origins_are_validated_only_when_configured() {
    let config = public_config(|key| match key {
        "CONTROL_PANEL_URL" => Some("http://control-panel-api:8000".into()),
        "CONTROL_PANEL_UI_URL" => Some("http://control-panel-ui:8080".into()),
        _ => public_fixture_value(key, "production"),
    })
    .unwrap();
    assert!(config.runtime.api.is_some());
    assert!(config.runtime.ui.is_some());
}

#[test]
fn public_panel_ui_rejects_noncanonical_endpoint() {
    assert!(
        public_config(|key| match key {
            "CONTROL_PANEL_UI_URL" => Some("http://outside.test:8080".into()),
            _ => public_fixture_value(key, "production"),
        })
        .is_err()
    );
}

#[test]
fn public_panel_api_rejects_noncanonical_endpoints() {
    for origin in [
        "http://outside.test:8000",
        "",
        " http://control-panel-api:8000",
    ] {
        assert!(
            public_config(|key| match key {
                "CONTROL_PANEL_URL" => Some(origin.into()),
                _ => public_fixture_value(key, "production"),
            })
            .is_err()
        );
    }
}

fn public_credentials() -> std::collections::HashMap<&'static str, &'static str> {
    std::collections::HashMap::from([
        ("DEPLOYMENT_ENVIRONMENT", "production"),
        ("OIDC_ISSUER_URL", "https://auth.example"),
        ("SERVICE_URL_GATEWAY", "https://gateway.example"),
        ("VALKEY_URL", "redis://valkey:6379/0"),
        ("VALKEY_PASSWORD", "synthetic-cache"),
        ("BRIAREUS_SERVICE_TOKEN", "synthetic-service"),
        ("OIDC_PROVISIONING_TOKEN", "synthetic-provisioner"),
        ("OIDC_AUDIENCE", "synthetic-project"),
        ("OIDC_CLIENT_ID", "synthetic-public"),
        ("OIDC_TOKEN_VERIFICATION", "jwt"),
    ])
}

fn config_for_credentials(
    env: &std::collections::HashMap<&str, &str>,
) -> anyhow::Result<GatewayConfig> {
    public_config(|key| env.get(key).map(|value| (*value).to_owned()))
}

#[test]
fn deployed_jwt_credentials_are_independent_of_machine_credentials() {
    assert!(config_for_credentials(&public_credentials()).is_ok());
}

#[test]
fn retired_introspection_client_aliases_cannot_replace_the_application_key() {
    let mut env = public_credentials();
    env.insert("OIDC_TOKEN_VERIFICATION", "introspection");
    env.insert("OIDC_INTROSPECTION_CLIENT_ID", "legacy-resource");
    env.insert(
        "OIDC_INTROSPECTION_CLIENT_SECRET",
        "synthetic-legacy-secret",
    );
    let failure = config_for_credentials(&env)
        .err()
        .expect("missing application key");
    assert!(
        failure
            .to_string()
            .contains("MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL")
    );
    env.insert("MACHINE_OAUTH_CLIENT_ID", "synthetic-machine");
    env.insert("MACHINE_OAUTH_CLIENT_SECRET", "synthetic-machine-secret");
    assert!(config_for_credentials(&env).is_err());
}

#[test]
fn introspection_rejects_malformed_application_key() {
    let mut env = public_credentials();
    env.insert("OIDC_TOKEN_VERIFICATION", "introspection");
    env.insert(
        "MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL",
        "not-an-application-key",
    );
    assert!(config_for_credentials(&env).is_err());
}

#[test]
fn public_browser_client_rejects_retired_panel_client_alias() {
    let mut env = public_credentials();
    env.remove("OIDC_CLIENT_ID");
    env.insert("OIDC_PANEL_CLIENT_ID", "synthetic-public");
    let failure = config_for_credentials(&env)
        .err()
        .expect("invalid configuration");
    assert!(failure.to_string().contains("OIDC_CLIENT_ID"));
}

#[test]
fn public_origins_cannot_be_insecure_or_loopback() {
    assert!(external_https("https://auth.example/realms/briareus"));
    for url in [
        "http://auth.example",
        "https://localhost",
        "https://127.0.0.1",
        "https://127.0.0.2",
        "https://localhost.",
        "https://0.0.0.0",
        "https://[::ffff:127.0.0.1]",
        "https://example.localhost",
        "https://[::1]",
        "https://user:pass@auth.example",
        "https://auth.example?x=y",
        "https://auth.example#fragment",
    ] {
        assert!(!external_https(url), "{url}");
    }
}

#[test]
fn empty_capture_setting_follows_clickhouse_and_respects_opt_out() {
    let empty = |_: &str| Some(String::new());
    assert_eq!(
        build_detail_capture("n", true, &empty).selection.as_deref(),
        Some("history")
    );
    assert!(build_detail_capture("n", false, &empty).selection.is_none());
    assert_eq!(
        build_detail_capture("n", true, &|_| Some("off".into()))
            .selection
            .as_deref(),
        Some("off")
    );
}
