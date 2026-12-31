use super::*;
use briareus_service_discovery_rs::DiscoveryRegistry;

const ROUTE: &str = "/svc/fixture-cloud/mcp";

async fn target() -> (Url, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/health/discovery",
        get(|| async {
            axum::Json(serde_json::json!({
                "service": {"id":"fixture-cloud", "name":"Fixture", "group":"svc"},
                "environment":"test", "ready":true
            }))
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (Url::parse(&origin).unwrap(), task)
}

fn fixture(origin: Url) -> (GatewayDirectory, DiscoveryRegistry) {
    let port = std::env::var("BRIAREUS_TEST_VALKEY_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let mut config = unreachable_registry_config(port);
    let id = ServiceIdentity::new("fixture-cloud", "Fixture", "svc").unwrap();
    config.targets.insert(id.id.clone(), origin);
    let registry = DiscoveryRegistry::new(config.discovery.clone().unwrap(), &id, &"a".repeat(32))
        .unwrap()
        .unwrap();
    let pins = briareus_service_catalog::builtin_services().unwrap();
    (GatewayDirectory::new(pins, config).unwrap(), registry)
}

#[tokio::test]
#[ignore = "requires disposable loopback Valkey with fixture credentials"]
async fn one_gateway_accepts_and_withdraws_an_unpinned_hand() {
    let (origin, task) = target().await;
    let (directory, registry) = fixture(origin);
    let pin = directory.lookup_identity("/svc/github/mcp").await.unwrap();
    assert!(directory.lookup(ROUTE).await.is_none());
    registry.announce().await.unwrap();
    tokio::time::sleep(SNAPSHOT_TTL + Duration::from_millis(100)).await;
    let service = directory.lookup(ROUTE).await.unwrap();
    assert_eq!(service.identity.id, "fixture-cloud");
    assert_eq!(service.failure, None);
    registry.withdraw().await.unwrap();
    tokio::time::sleep(SNAPSHOT_TTL + Duration::from_millis(100)).await;
    assert!(directory.lookup(ROUTE).await.is_none());
    assert_eq!(
        directory.lookup_identity("/svc/github/mcp").await.unwrap(),
        pin
    );
    task.abort();
}
