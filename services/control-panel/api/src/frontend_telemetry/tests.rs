use super::*;
use axum::{Router, body::Bytes, http::HeaderMap, routing::post};
use opentelemetry_proto::tonic::{
    collector::logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceRequest},
    common::v1::any_value,
};

pub(super) fn config(endpoint: String) -> TelemetryConfig {
    TelemetryConfig {
        endpoint,
        bearer_token: "fixture-otel-token".into(),
        environment: "test".into(),
        service_name: "briareus-control-panel-api".into(),
        scope: "control-panel-api".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    }
}
fn batch(count: usize) -> Batch {
    serde_json::from_value(json!({"events":vec![json!({
        "id":"SECRET","name":"api.request","level":"warn","occurredAt":"2026-01-01T00:00:00Z",
        "route":"#git/github/SECRET","durationMs":12.5,
        "attributes":{"path":"/api/accounts/SECRET?token=SECRET","method":"GET","status":404,
            "duration_ms":99,"error_message":"SECRET","request_id":"SECRET","api_key":"SECRET"}
    });count]}))
    .unwrap()
}

#[tokio::test]
async fn shared_collector_receives_full_projected_batch() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let app = Router::new().route(
        "/v1/logs",
        post(move |headers: HeaderMap, body: Bytes| {
            let tx = tx.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer fixture-otel-token");
                assert_eq!(headers["content-type"], "application/x-protobuf");
                tx.send(ExportLogsServiceRequest::decode(body).unwrap())
                    .await
                    .unwrap();
                Bytes::new()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let telemetry = Telemetry::new(&config(format!("http://{address}/v1/traces"))).unwrap();
    let ack = telemetry.enqueue(batch(100)).await.unwrap();
    assert_eq!(ack["accepted"], 100);
    assert_eq!(ack["forwarding_configured"], true);
    assert_eq!(ack["forwarded_batches"], 0);
    let worker = tokio::spawn(telemetry.clone().run());
    let request = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!format!("{request:?}").contains("SECRET"));
    let resource = &request.resource_logs[0];
    assert!(
        resource
            .resource
            .as_ref()
            .unwrap()
            .attributes
            .iter()
            .any(|a| a.key == "service.name"
                && a.value.as_ref().and_then(|v| v.value.as_ref())
                    == Some(&any_value::Value::StringValue(
                        "briareus-control-panel-api".into()
                    )))
    );
    let scope = &resource.scope_logs[0];
    assert_eq!(scope.scope.as_ref().unwrap().name, "briareus.frontend");
    assert_eq!(scope.log_records.len(), 100);
    for record in &scope.log_records {
        assert_eq!(record.severity_number, 13);
        assert_eq!(record.severity_text, "WARNING");
        assert_eq!(
            record.body.as_ref().unwrap().value,
            Some(any_value::Value::StringValue("api.request".into()))
        );
        assert_eq!(record.time_unix_nano, 1_767_225_600_000_000_000);
        let attributes: BTreeMap<_, _> = record
            .attributes
            .iter()
            .map(|a| {
                (
                    a.key.as_str(),
                    a.value.as_ref().unwrap().value.as_ref().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            attributes["frontend.path"],
            &any_value::Value::StringValue("/api/accounts".into())
        );
        assert_eq!(
            attributes["frontend.route"],
            &any_value::Value::StringValue("git".into())
        );
        assert_eq!(
            attributes["frontend.duration_ms"],
            &any_value::Value::DoubleValue(12.5)
        );
        assert_eq!(attributes.len(), record.attributes.len());
        assert!(!attributes.contains_key("frontend.request_id"));
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while telemetry.forwarded.load(Ordering::Relaxed) != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(telemetry.dropped.load(Ordering::Relaxed), 0);
    worker.abort();
    server.abort();
}

#[tokio::test]
async fn partial_success_is_not_reported_as_full_delivery_or_replayed() {
    let attempts = Arc::new(AtomicU64::new(0));
    let calls = attempts.clone();
    let app = Router::new().route(
        "/v1/logs",
        post(move || {
            calls.fetch_add(1, Ordering::Relaxed);
            async {
                ExportLogsServiceResponse {
                    partial_success: Some(ExportLogsPartialSuccess {
                        rejected_log_records: 1,
                        error_message: "fixture".into(),
                    }),
                }
                .encode_to_vec()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let telemetry = Telemetry::new(&config(format!("http://{address}"))).unwrap();
    telemetry.enqueue(batch(2)).await.unwrap();
    let worker = tokio::spawn(telemetry.clone().run());
    tokio::time::timeout(Duration::from_secs(2), async {
        while telemetry.dropped.load(Ordering::Relaxed) != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(telemetry.forwarded.load(Ordering::Relaxed), 0);
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
    worker.abort();
    server.abort();
}

#[tokio::test]
async fn disabled_and_invalid_batches_do_not_queue() {
    let telemetry = Telemetry::new(&config(String::new())).unwrap();
    assert_eq!(
        telemetry.enqueue(batch(1)).await.unwrap()["forwarding_configured"],
        false
    );
    assert!(telemetry.queue.lock().await.is_empty());
    assert!(telemetry.enqueue(batch(0)).await.is_err());
    assert!(telemetry.enqueue(batch(101)).await.is_err());
}
