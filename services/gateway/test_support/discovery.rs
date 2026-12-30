#[path = "live.rs"]
mod live;

use super::*;
use axum::{
    Router,
    body::{Body, Bytes},
    routing::get,
};
use futures_util::{StreamExt, stream};
use std::convert::Infallible;

#[test]
fn probe_outcomes_preserve_failure_identity_and_snapshot_expiry() {
    let valid_until = Instant::now() + Duration::from_secs(10);
    assert_eq!(classify_probe_outcome(&Ok(()), valid_until), None);
    assert_eq!(
        classify_probe_outcome(&Ok(()), Instant::now() - Duration::from_secs(1)),
        Some(DiscoveryFailure::SnapshotExpired)
    );
    assert_eq!(
        classify_probe_outcome(&Err(DiscoveryFailure::IdentityMismatch), valid_until),
        Some(DiscoveryFailure::IdentityMismatch)
    );
}

fn unreachable_registry_config(port: u16) -> DirectoryConfig {
    DirectoryConfig {
        environment: "test".into(),
        discovery: Some(briareus_service_discovery_rs::DiscoveryConfig {
            enabled: true,
            valkey_url: format!("redis://127.0.0.1:{port}/0"),
            username: "default".into(),
            password: "fixture".into(),
            namespace: "briareus:v1".into(),
            environment: "test".into(),
        }),
        targets: BTreeMap::new(),
    }
}

fn unreachable_registry_directory() -> (GatewayDirectory, ServiceIdentity) {
    let port = {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
    let directory =
        GatewayDirectory::new(vec![identity.clone()], unreachable_registry_config(port)).unwrap();
    (directory, identity)
}

#[tokio::test]
async fn known_route_identity_remains_discoverable_during_registry_outage() {
    let (directory, identity) = unreachable_registry_directory();
    assert_eq!(
        directory.lookup_identity("/svc/github/mcp").await.unwrap(),
        identity
    );
    assert_eq!(
        directory.backend_mcp_url(&identity),
        "http://github-mcp-hand:8000/mcp"
    );
}

#[tokio::test]
async fn known_routes_fail_closed_without_a_live_registry() {
    let (directory, _) = unreachable_registry_directory();
    let available =
        tokio::time::timeout(Duration::from_secs(6), directory.lookup("/svc/github/mcp"))
            .await
            .expect("registry outage must be bounded")
            .unwrap();
    assert_eq!(
        available.failure,
        Some(DiscoveryFailure::RegistryUnavailable)
    );
    assert!(directory.lookup("/svc/unknown/mcp").await.is_none());
}

fn wrong_identity_router() -> Router {
    Router::new().route(
        "/health/discovery",
        get(|| async {
            axum::Json(serde_json::json!({
                "service":{"id":"gitlab","name":"GitLab","group":"svc"},
                "environment":"test","ready":true
            }))
        }),
    )
}

fn directory_with_test_target(identity: ServiceIdentity, origin: &str) -> GatewayDirectory {
    let id = identity.id.clone();
    GatewayDirectory::new(
        vec![identity],
        DirectoryConfig {
            environment: "test".into(),
            discovery: None,
            targets: BTreeMap::from([(id, Url::parse(origin).unwrap())]),
        },
    )
    .unwrap()
}

#[test]
fn private_probe_and_mcp_routing_share_the_selected_service_origin() {
    let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
    let directory = directory_with_test_target(identity.clone(), "http://127.0.0.1:12345/");
    assert_eq!(
        directory.probe_url(&identity).unwrap().as_str(),
        "http://127.0.0.1:12345/health/discovery"
    );
    assert_eq!(
        directory.backend_mcp_url(&identity),
        "http://127.0.0.1:12345/mcp"
    );
}

#[tokio::test]
async fn private_probe_cannot_substitute_another_service_identity() {
    let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let provider = wrong_identity_router();
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let directory = directory_with_test_target(identity.clone(), &origin);
    assert_eq!(
        directory.probe(&identity).await,
        Err(DiscoveryFailure::IdentityMismatch)
    );
    task.abort();
}

fn oversized_chunked_body() -> Body {
    let chunks = stream::iter([
        Ok::<_, Infallible>(Bytes::from(vec![b' '; MAX_PROBE_BYTES])),
        Ok(Bytes::from_static(b"x")),
    ])
    .chain(stream::pending());
    Body::from_stream(chunks)
}

fn bounded_chunked_body() -> Body {
    Body::from_stream(stream::iter([
        Ok::<_, Infallible>(Bytes::from(vec![b' '; MAX_PROBE_BYTES / 2])),
        Ok(Bytes::from(vec![b' '; MAX_PROBE_BYTES / 2])),
    ]))
}

fn chunked_probe_router() -> Router {
    Router::new()
        .route("/oversized", get(|| async { oversized_chunked_body() }))
        .route("/at-limit", get(|| async { bounded_chunked_body() }))
}

async fn verify_chunked_probe_contract(client: &Client, base: &str) {
    let response = client
        .get(format!("{base}/oversized"))
        .send()
        .await
        .unwrap();
    assert!(response.content_length().is_none());
    assert_eq!(
        read_probe_body(response).await,
        Err(DiscoveryFailure::ProbeInvalidResponse)
    );
    let response = client.get(format!("{base}/at-limit")).send().await.unwrap();
    assert!(response.content_length().is_none());
    assert_eq!(
        read_probe_body(response).await.unwrap().len(),
        MAX_PROBE_BYTES
    );
}

#[tokio::test]
async fn chunked_probe_stops_at_limit_without_waiting_for_eof() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let provider = chunked_probe_router();
    let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    let client = Client::builder().no_proxy().build().unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        verify_chunked_probe_contract(&client, &base),
    )
    .await;
    task.abort();
    result.expect("oversized chunked response must be rejected before EOF");
}
