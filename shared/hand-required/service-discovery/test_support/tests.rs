use super::*;

fn sample_registry_timing() -> RegistryTiming {
    RegistryTiming {
        connect: Duration::from_secs(1),
        socket: Duration::from_secs(1),
        failure_grace: Duration::from_secs(15),
        warning_interval: Duration::from_secs(300),
    }
}

fn disabled_config() -> DiscoveryConfig {
    DiscoveryConfig {
        enabled: false,
        valkey_url: String::new(),
        username: String::new(),
        password: String::new(),
        namespace: String::new(),
        environment: String::new(),
    }
}

fn unsafe_enabled_config(mut config: DiscoveryConfig) -> DiscoveryConfig {
    config.enabled = true;
    config.valkey_url = "redis://user:pass@valkey:6379/0".into();
    config.username = "default".into();
    config.password = "secret".into();
    config.namespace = "briareus:v1".into();
    config.environment = "production".into();
    config
}

#[test]
fn registration_warning_is_bounded_and_recovery_resets_episode() {
    let timing = sample_registry_timing();
    let start = Instant::now();
    let mut failure = FailureEpisode::default();
    for elapsed in [0, 5, 10] {
        assert!(!failure.failed(start + Duration::from_secs(elapsed), timing));
    }
    assert!(failure.failed(start + Duration::from_secs(15), timing));
    assert!(!failure.failed(start + Duration::from_secs(20), timing));
    assert!(failure.failed(start + Duration::from_secs(315), timing));
    assert_eq!(
        failure.recovered(start + Duration::from_secs(320)),
        Some((Duration::from_secs(320), 6))
    );
    assert_eq!(failure.recovered(start + Duration::from_secs(321)), None);
    assert!(!failure.failed(start + Duration::from_secs(322), timing));
}

#[test]
fn resp_reader_rejects_oversized_and_malformed_boundaries() {
    assert_eq!(resp_length(b"$8192", b'$', 8192).unwrap(), 8192);
    assert!(resp_length(b"$8193", b'$', 8192).is_err());
    assert!(resp_length(b"*-1", b'*', 1024).is_err());
    let mut bytes = vec![b'x'; 510];
    assert!(DiscoveryReader::append_resp_chunk(&mut bytes, b"aa\r\n").is_err());
    assert!(DiscoveryReader::finish_resp_line(b"bad\n".to_vec()).is_err());
    assert_eq!(
        DiscoveryReader::finish_resp_line(b"ok\r\n".to_vec()).unwrap(),
        b"ok"
    );
}

#[test]
fn scan_cursor_rejects_invalid_or_unbounded_values() {
    assert_eq!(
        DiscoveryReader::validated_scan_cursor(Some("0".into())).unwrap(),
        "0"
    );
    for invalid in [None, Some("x".into()), Some("2".repeat(25))] {
        assert!(DiscoveryReader::validated_scan_cursor(invalid).is_err());
    }
}

#[test]
fn identity_is_provider_generic_and_fail_closed() {
    let github = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
    assert_eq!(github.id, "github");
    assert_eq!(github.mcp_path(), "/svc/github/mcp");
    assert_eq!(
        ServiceIdentity::new("server", "Server", "infrastructure")
            .unwrap()
            .mcp_path(),
        "/infrastructure/server/mcp"
    );
    assert_eq!(github.internal_origin(), "http://github-mcp-hand:8000");
    assert!(ServiceIdentity::new("GITHUB", "GitHub", "svc").is_err());
    assert!(ServiceIdentity::new("github", "GitHub", "admin").is_err());
    assert!(ServiceIdentity::new("github", "", "svc").is_err());
}

#[test]
fn disabled_skips_valkey_and_rejects_unsafe_config() {
    let config = disabled_config();
    let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
    assert!(
        DiscoveryRegistry::new(config.clone(), &identity, "not-instance")
            .unwrap()
            .is_none()
    );
    assert!(
        DiscoveryRegistry::new(
            unsafe_enabled_config(config),
            &identity,
            "a".repeat(32).as_str()
        )
        .is_err()
    );
}
