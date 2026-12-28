use super::*;
use axum::{
    Json, Router,
    extract::{Query, State},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
#[derive(Clone)]
struct Fixture(Arc<Mutex<Value>>);
async fn meta(State(s): State<Fixture>, headers: HeaderMap) -> Response {
    assert_eq!(headers[header::HOST], HOST);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
    Json(s.0.lock().unwrap().clone()).into_response()
}
fn auth_failure(token: &str) -> Option<StatusCode> {
    match token {
        "invalid" => Some(StatusCode::UNAUTHORIZED),
        "denied" => Some(StatusCode::FORBIDDEN),
        _ => None,
    }
}

fn protocol_verification_failure(token: &str) -> Option<Response> {
    match token {
        "internal-rejected" => Some(
            (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
            )
                .into_response(),
        ),
        "oversized" => Some("x".repeat(MAX_MESSAGE + 1).into_response()),
        "redirect" => Some(
            (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, "https://example.test/")],
            )
                .into_response(),
        ),
        _ => None,
    }
}

fn verification_failure(token: &str) -> Option<Response> {
    if let Some(status) = auth_failure(token) {
        return Some(status.into_response());
    }
    protocol_verification_failure(token)
}

fn fixture_principal(token: &str) -> Value {
    json!({"version":1,"node_id":if token=="wrong-node"{"other"}else{"node"},
        "subject":"sub","username":"user","display_name":"User",
        "roles":if token=="missing-role"{vec!["other"]}else{vec!["node"]},
        "expires_at":Utc::now().timestamp()+if token=="expired"{-1}else{120},
        "client_id":"test","scopes":["openid"]})
}

async fn verify(headers: HeaderMap, Json(value): Json<Value>) -> Response {
    assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
    let token = value["token"].as_str().unwrap();
    if let Some(response) = verification_failure(token) {
        return response;
    }
    Json(fixture_principal(token)).into_response()
}

async fn audit(
    headers: HeaderMap,
    Query(args): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    assert_eq!(headers[header::HOST], HOST);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
    assert_eq!(args["cursor"], "0");
    assert_eq!(args["max_bytes"], "16384");
    Json(json!({"version":1,"cursor":0,"next_cursor":128,"eof":true,
        "total_bytes":128,"limit_bytes":65536,"records":[]}))
    .into_response()
}
async fn recent(
    headers: HeaderMap,
    Query(args): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    assert_eq!(headers[header::HOST], HOST);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
    assert_eq!(args["limit"], "100");
    if let Some(cursor) = args.get("before") {
        assert_eq!(cursor, "12");
    }
    Json(json!({"version":1,"records":[],"limit":100,"scan_limited":false})).into_response()
}
async fn history(
    headers: HeaderMap,
    Query(args): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    assert_eq!(headers[header::HOST], HOST);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
    Json(json!(args)).into_response()
}

async fn call_detail(
    headers: HeaderMap,
    Query(args): Query<std::collections::BTreeMap<String, String>>,
    Json(proof): Json<Value>,
) -> Response {
    assert_eq!(headers[header::HOST], HOST);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
    assert_eq!(args.len(), 2);
    assert_eq!(args["node"], "node");
    assert_eq!(proof, json!({"token":"actor-fixture"}));
    match args["id"].as_str() {
        "0" => Json(json!({"version":1,"node":"node","id":0,"request":{"state":"recorded","filtered":true,"value":null},"response":{"state":"omitted"}})).into_response(),
        "1" => StatusCode::NOT_FOUND.into_response(),
        "2" => StatusCode::FORBIDDEN.into_response(),
        "3" => Json(json!({"version":1,"node":"node","id":3,"request":{"state":"recorded","filtered":false,"value":"synthetic"},"response":{"state":"not_recorded"}})).into_response(),
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn gateway_fixture(state: &Fixture) -> (GatewayIdentity, tokio::task::JoinHandle<()>) {
    let router = Router::new()
        .route(METADATA, get(meta))
        .route(VERIFY, post(verify))
        .route(AUDIT, get(audit))
        .route(AUDIT_RECENT, get(recent))
        .route("/internal/audit/v1/search", get(history))
        .route("/internal/audit/v1/metrics", get(history))
        .route("/internal/audit/v1/detail", post(call_detail))
        .with_state(state.clone());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let secret = ServiceToken::new("internal-fixture").unwrap();
    let client = GatewayIdentity::connect_at(&secret, &format!("http://{addr}"))
        .await
        .unwrap();
    (client, server)
}

async fn assert_gateway_recent_audit(client: &GatewayIdentity) {
    assert_eq!(client.node_id(), "node");
    assert_eq!(
        client.audit_recent(Some(12), 100).await.unwrap()["limit"],
        100
    );
    assert_eq!(
        client.audit_recent(None, 100).await.unwrap()["records"],
        json!([])
    );
    assert_eq!(
        client.audit_recent(None, 101).await.err(),
        Some(IdentityError::Unavailable)
    );
}

async fn assert_gateway_audit_page(client: &GatewayIdentity) {
    assert_eq!(
        client.audit_page(0, 16384).await.unwrap()["next_cursor"],
        128
    );
    assert_eq!(
        client.audit_page(0, 1).await.err(),
        Some(IdentityError::Unavailable)
    );
}

async fn assert_gateway_identity_denials(client: &GatewayIdentity) {
    for (token, error) in [
        ("invalid", IdentityError::Unauthorized),
        ("denied", IdentityError::Denied),
        ("expired", IdentityError::Unauthorized),
        ("wrong-node", IdentityError::Denied),
        ("missing-role", IdentityError::Denied),
        ("internal-rejected", IdentityError::Unavailable),
        ("oversized", IdentityError::Unavailable),
        ("redirect", IdentityError::Unavailable),
    ] {
        assert_eq!(client.verify(token).await.err(), Some(error));
    }
}

fn bearer_headers(origin: Option<&'static str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer valid"),
    );
    if let Some(origin) = origin {
        headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
    }
    headers
}

#[tokio::test]
async fn call_detail_pins_node_and_rejects_unfiltered_or_forbidden_content() {
    let state = Fixture(Arc::new(Mutex::new(
        json!({"version":1,"node_id":"node","public_origin":"https://panel.example.test"}),
    )));
    let (client, server) = gateway_fixture(&state).await;
    assert_call_detail_responses(&client).await;
    server.abort();
}

async fn assert_call_detail_responses(client: &GatewayIdentity) {
    let captured = client.audit_detail(0, "actor-fixture").await.unwrap();
    assert!(captured.is_some());
    for hidden in [1, 2] {
        let item = client.audit_detail(hidden, "actor-fixture").await.unwrap();
        assert!(item.is_none());
    }
    assert!(client.audit_detail(3, "actor-fixture").await.is_err());
}

async fn assert_gateway_origin_pin(client: &GatewayIdentity, state: &Fixture) {
    let mut headers = bearer_headers(None);
    assert_eq!(
        client.require_mutation(&headers).await.err(),
        Some(IdentityError::Origin)
    );
    headers.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://panel.example.test"),
    );
    assert_eq!(
        client.require_mutation(&headers).await.unwrap().subject,
        "sub"
    );
    assert_gateway_origin_rollover(client, state, &mut headers).await;
}

async fn assert_gateway_origin_rollover(
    client: &GatewayIdentity,
    state: &Fixture,
    headers: &mut HeaderMap,
) {
    state.0.lock().unwrap()["public_origin"] = json!("https://changed.example.test");
    assert_eq!(
        client.require_mutation(headers).await.err(),
        Some(IdentityError::Origin)
    );
    headers.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://changed.example.test"),
    );
    assert!(client.require_mutation(headers).await.is_ok());
}

async fn assert_gateway_duplicate_and_node_drift(client: &GatewayIdentity, state: &Fixture) {
    let mut headers = bearer_headers(Some("https://changed.example.test"));
    headers.append(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer duplicate"),
    );
    assert_eq!(
        client.request_principal(&headers).await.err(),
        Some(IdentityError::Unauthorized)
    );
    state.0.lock().unwrap()["node_id"] = json!("changed-node");
    assert_eq!(
        client.public_origin().await.err(),
        Some(IdentityError::Unavailable)
    );
}

#[tokio::test]
async fn gateway_authority_pin_and_fail_closed() {
    let state = Fixture(Arc::new(Mutex::new(
        json!({"version":1,"node_id":"node","public_origin":"https://panel.example.test"}),
    )));
    let (client, server) = gateway_fixture(&state).await;
    assert_gateway_recent_audit(&client).await;
    for (metrics, key, value) in [(true, "days", "30"), (false, "tool", "worker_status")] {
        let parameters = [(key.to_string(), value.to_string())].into();
        assert_eq!(
            client.call_history(metrics, &parameters).await.unwrap()[key],
            value
        );
    }
    assert_gateway_audit_page(&client).await;
    assert_gateway_identity_denials(&client).await;
    assert_gateway_origin_pin(&client, &state).await;
    assert_gateway_duplicate_and_node_drift(&client, &state).await;
    server.abort();
}

fn assert_internal_token_rejects_duplicate_headers() {
    let secret = ServiceToken::new("fixture").unwrap();
    let mut headers = HeaderMap::new();
    assert!(secret.authorize(&headers).is_err());
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer fixture"),
    );
    assert!(secret.authorize(&headers).is_ok());
    headers.append(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer fixture"),
    );
    assert!(secret.authorize(&headers).is_err());
}

fn assert_public_origin_is_canonical() {
    for value in [
        "https://example.test/",
        "https://user@example.test",
        "http://example.test",
        "https://example.test?x",
        "https://example.test:0",
    ] {
        assert!(!valid_public_origin(value), "{value}");
    }
    assert!(valid_public_origin("http://127.0.0.1:1234"));
    assert!(valid_public_origin("https://example.test"));
}

#[test]
fn internal_token_and_origin_reject_ambiguity() {
    assert_internal_token_rejects_duplicate_headers();
    assert_public_origin_is_canonical();
}
