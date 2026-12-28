use super::super::{GatewayTelemetry, McpGateway, SESSION_HEADER, SessionOwner};
use super::{ANSWER, Bytes, Method, REQUEST, Temp, Value, hand_endpoint, relay_owner};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use briareus_service_discovery_rs::ServiceIdentity;

const RAW: &str = "opaque-upstream-key";
async fn start_telemetry(endpoint: String) -> GatewayTelemetry {
    tokio::task::spawn_blocking(move || {
        GatewayTelemetry::start(briareus_telemetry::TelemetryConfig {
            endpoint,
            bearer_token: "synthetic-collector".into(),
            environment: "test".into(),
            service_name: "briareus-test".into(),
            scope: "gateway".into(),
            namespace: "briareus".into(),
            metric_interval: std::time::Duration::from_secs(60),
        })
        .unwrap()
    })
    .await
    .unwrap()
}
async fn trace_receiver() -> (
    GatewayTelemetry,
    tokio::sync::mpsc::UnboundedReceiver<Bytes>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let app = axum::Router::new()
        .route(
            "/v1/traces",
            axum::routing::post(move |data: Bytes| async move {
                sender.send(data).unwrap();
            }),
        )
        .fallback(|| async {});
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let telemetry = start_telemetry(endpoint).await;
    (telemetry, receiver, task)
}

async fn send(
    gateway: &McpGateway,
    service: &ServiceIdentity,
    url: &str,
    principal: &VerifiedPrincipal,
) {
    let request = Request::post("/svc/fixture/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header(SESSION_HEADER, RAW)
        .body(Body::from(REQUEST))
        .unwrap();
    let reply = gateway
        .handle(service.clone(), url.to_owned(), principal, request)
        .await;
    assert_eq!(
        to_bytes(reply.into_body(), 65536).await.unwrap().as_ref(),
        ANSWER.as_bytes()
    );
}
async fn context(gateway: &McpGateway) -> Value {
    let recent = gateway.audit_recent(None, 2).await.unwrap();
    for key in ["session_label", "trace_id", "span_id", RAW] {
        assert!(!recent.to_string().contains(key));
    }
    let id = recent["records"][0]["id"].as_u64().unwrap();
    let entry = gateway.audit_detail(id).await.unwrap().unwrap();
    assert!(!entry.to_string().contains(RAW));
    assert_eq!(entry["actor"]["login"], "fixture");
    let context = &entry["summary"];
    assert!(
        context["session_label"]
            .as_str()
            .unwrap()
            .starts_with("session-")
    );

    context.clone()
}
async fn exercise(gateway: &McpGateway, url: &str) -> Value {
    let principal = relay_owner("private-owner");
    let owner = SessionOwner::from_principal(&principal).unwrap();
    let service = ServiceIdentity::new("fixture", "Fixture", "svc").unwrap();
    let boundary = gateway.boundary(service.clone(), url).await.unwrap();
    boundary
        .admit(None, &owner, &Method::POST)
        .unwrap()
        .complete(StatusCode::OK, Some(RAW), &Method::POST)
        .unwrap();

    send(gateway, &service, url, &principal).await;
    let first = context(gateway).await;
    send(gateway, &service, url, &principal).await;
    let context = context(gateway).await;
    assert_eq!(context["session_label"], first["session_label"]);
    assert_ne!(context["span_id"], first["span_id"]);

    context
}
fn verify_trace(summary: &Value, captured: &[u8]) {
    for (key, n) in [("trace_id", 16), ("span_id", 8)] {
        let hex = summary[key].as_str().unwrap();
        assert_eq!(hex.len(), n * 2);
        let id = (0..n)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(captured.windows(n).filter(|bytes| *bytes == id).count(), 1);
    }
    assert!(
        !captured
            .windows(RAW.len())
            .any(|bytes| bytes == RAW.as_bytes())
    );
}
#[tokio::test]
async fn private_call_context_matches_exported_trace_and_masks_session() {
    let dir = Temp::new();
    let (telemetry, mut receiver, collector) = trace_receiver().await;
    let gateway = McpGateway::new(&dir.0, 65536)
        .unwrap()
        .with_audit_telemetry(telemetry.clone());
    let (url, hand) = hand_endpoint().await;

    let summary = exercise(&gateway, &url).await;
    tokio::task::spawn_blocking(move || telemetry.shutdown())
        .await
        .unwrap();
    let mut captured = Vec::new();
    while let Ok(batch) = receiver.try_recv() {
        captured.extend_from_slice(&batch);
    }
    verify_trace(&summary, &captured);
    hand.abort();
    collector.abort();
}
