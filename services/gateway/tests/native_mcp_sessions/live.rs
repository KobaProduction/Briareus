//! Real authenticated Gateway with a persistent peer and a transient Valkey lease.
use super::peer::*;
use super::*;
use briareus_service_discovery_rs::{DiscoveryConfig, DiscoveryRegistry, ServiceIdentity};

fn config() -> DiscoveryConfig {
    let port: u16 = std::env::var("BRIAREUS_TEST_VALKEY_PORT")
        .unwrap()
        .parse()
        .unwrap();
    DiscoveryConfig {
        enabled: true,
        valkey_url: format!("redis://127.0.0.1:{port}/0"),
        username: "default".into(),
        password: "fixture".into(),
        namespace: format!("mcp:test:{}", std::process::id()),
        environment: "test".into(),
    }
}

struct Service {
    hand: Hand,
    path: &'static str,
    registry: DiscoveryRegistry,
}

impl Service {
    async fn start(id: &str, name: &'static str, path: &'static str) -> Self {
        let identity = ServiceIdentity::new(id, name, "svc").unwrap();
        let registry = DiscoveryRegistry::new(config(), &identity, &"1".repeat(32))
            .unwrap()
            .unwrap();
        let probe = json!({"service":identity, "environment":"test","ready":true});
        let routes = Router::new().route("/health/discovery", get(move || async { Json(probe) }));
        Self {
            hand: Hand::with_routes(name, routes).await,
            path,
            registry,
        }
    }

    fn route(&self) -> HandRoute<'_> {
        HandRoute {
            path: self.path,
            name: self.hand.state.name,
            state: &self.hand.state,
        }
    }
}

async fn start_registered_gateway(issuer: &Issuer, peer: &Service, added: &Service) -> Gateway {
    let port = unused_port();
    let home = gateway_test_home(port);
    fs::create_dir_all(&home).unwrap();
    let targets = json!({"github":peer.hand.origin, "fixture-cloud":added.hand.origin});
    let mut vars = gateway_variables(issuer, targets, port, &home);
    vars.extend(registry_environment(config()));
    let mut gateway = Gateway {
        process: spawn_test_gateway(vars),
        home,
        origin: format!("http://127.0.0.1:{port}"),
        http: gateway_test_http(),
    };
    gateway.wait_ready().await;
    gateway
}

fn registry_environment(cfg: DiscoveryConfig) -> [(&'static str, String); 3] {
    [
        ("VALKEY_URL", cfg.valkey_url),
        ("VALKEY_NAMESPACE", cfg.namespace),
        ("VALKEY_PASSWORD", cfg.password),
    ]
}

async fn exercise_transient(gateway: &Gateway, token: &str, new: &Service) {
    let route = new.route();
    let initial = hand_initialize_request(gateway, token, &route).await;
    assert_eq!(initial.status(), StatusCode::NOT_FOUND);
    new.registry.announce().await.unwrap();
    // Refresh on demand after the existing five-second directory snapshot expires.
    tokio::time::sleep(Duration::from_millis(5200)).await;
    let session = initialize_hand_session(gateway, token, &route).await;
    assert_hand_identify(gateway, token, &route, &session).await;
    assert_bearer_rejected(gateway, &route, &session, None, 10).await;
    // Leave the Hand operational but let its lease expire naturally.
    tokio::time::sleep(Duration::from_secs(21)).await;
    let expired = hand_initialize_request(gateway, token, &route).await;
    assert_eq!(expired.status(), StatusCode::NOT_FOUND);
}

async fn keep_session(gateway: &Gateway, token: &str, peer: &Service, session: &str) {
    loop {
        peer.registry.announce().await.unwrap();
        assert_hand_identify(gateway, token, &peer.route(), session).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

#[tokio::test]
#[ignore = "requires disposable loopback Valkey with fixture credentials"]
async fn authenticated_live_hand_expires_without_interrupting_a_peer() {
    let issuer = Issuer::start().await;
    let token = issuer.token();
    let peer = Service::start("github", "GitHub", "/svc/github/mcp").await;
    let hand = Service::start("fixture-cloud", "Fixture", "/svc/fixture-cloud/mcp").await;
    peer.registry.announce().await.unwrap();
    let gateway = start_registered_gateway(&issuer, &peer, &hand).await;
    let session = initialize_hand_session(&gateway, &token, &peer.route()).await;
    tokio::select! {
        _ = keep_session(&gateway, &token, &peer, &session) => unreachable!(),
        _ = exercise_transient(&gateway, &token, &hand) => {}
    }
    assert_hand_identify(&gateway, &token, &peer.route(), &session).await;
    assert_eq!(peer.hand.state.serial.load(Ordering::SeqCst), 1);
    peer.registry.withdraw().await.unwrap();
}
