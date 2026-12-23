use super::*;
use crate::identity::ServiceToken;
use axum::{
    Json, Router,
    extract::Query,
    http::{HeaderMap, StatusCode as HttpStatus},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const NODE: &str = "fixture-node";
const OLD_ACTOR: &str = "account-0123456789abcdef0123456789abcdef";
const AUTH: &str = "Bearer synthetic-private-service";

fn actor_fixture() -> Value {
    json!({"version":1,"node":NODE,"records":[
        {"id":0,"actor":{"kind":"oidc_account","label":OLD_ACTOR}},
        {"id":3,"actor":null}
    ]})
}

#[test]
fn verified_oidc_login_is_preserved_in_private_actor_projection() {
    let mut value = actor_fixture();
    value["records"][0]["actor"]["login"] = json!("local-admin");
    let ids = ActorIds::parse("0,3").unwrap();
    let decoded: GatewayCallActors = serde_json::from_value(value.clone()).unwrap();
    assert!(decoded.valid(&ids, NODE));
    assert_eq!(serde_json::to_value(decoded).unwrap(), value);
    value["records"][0]["actor"]["login"] = json!("bad\nlogin");
    assert!(
        !serde_json::from_value::<GatewayCallActors>(value)
            .unwrap()
            .valid(&ids, NODE)
    );
}

#[test]
fn rejects_empty_duplicate_and_noncanonical_ids() {
    const BAD: &[&str] = &[
        "",
        "0,0",
        "0,",
        "00",
        "1, 2",
        "+2",
        "9007199254740992",
        "1e2",
    ];
    for invalid in BAD {
        assert!(ActorIds::parse(invalid).is_none());
    }
}

#[test]
fn accepts_exactly_one_to_one_hundred_ids() {
    let full = (0..100)
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(ActorIds::parse(&full).unwrap().0.len(), 100);
    assert!(ActorIds::parse(&format!("{full},100")).is_none());
    assert_eq!(ActorIds::parse("0,3").unwrap().0, [0, 3]);
}

#[test]
fn label_page_requires_the_exact_node_and_order_without_duplicate_or_missing_ids() {
    let ids = ActorIds::parse("0,3").unwrap();
    let value = actor_fixture();
    let decoded: GatewayCallActors = serde_json::from_value(value.clone()).unwrap();
    assert!(decoded.valid(&ids, NODE));
    assert!(!decoded.valid(&ids, "elsewhere"));
    assert_eq!(serde_json::to_value(decoded).unwrap(), value);
    for ids_received in [&[0][..], &[0, 0], &[3, 0], &[0, 88]] {
        let mut value = actor_fixture();
        value["records"] = Value::Array(
            ids_received
                .iter()
                .map(|id| json!({"id":id,"actor":null}))
                .collect(),
        );
        let page: GatewayCallActors = serde_json::from_value(value).unwrap();
        assert!(!page.valid(&ids, NODE));
    }
}

#[test]
fn accepts_only_a_verified_alias_or_an_explicit_null() {
    let ids = ActorIds::parse("0,3").unwrap();
    let mut invalid_alias = actor_fixture();
    invalid_alias["records"][0]["actor"]["label"] = json!("synthetic-name");
    let page: GatewayCallActors = serde_json::from_value(invalid_alias).unwrap();
    assert!(!page.valid(&ids, NODE));
    for bad in [
        json!({"id": 0}),
        json!({"id":0,"actor":{"kind":"unknown","label":OLD_ACTOR}}),
        json!({"id":0,"actor":{"kind":"oidc_account","label":OLD_ACTOR,"subject":"synthetic-private"}}),
    ] {
        let mut value = actor_fixture();
        value["records"][0] = bad;
        assert!(serde_json::from_value::<GatewayCallActors>(value).is_err());
    }
}

fn assert_internal_headers(headers: HeaderMap) {
    assert_eq!(headers["host"], "gateway:8000");
    assert_eq!(headers["authorization"], AUTH);
}

async fn metadata(headers: HeaderMap) -> Json<Value> {
    assert_internal_headers(headers);
    Json(json!({"version":1,"node_id":NODE,"public_origin":"https://panel.example.test"}))
}

async fn private_actors(
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    assert_internal_headers(headers);
    assert_eq!(query, BTreeMap::from([("node".into(), NODE.into())]));
    assert_eq!(body["ids"], json!([0, 3]));
    match body["token"].as_str() {
        Some("synthetic-no-role") => HttpStatus::FORBIDDEN.into_response(),
        Some("synthetic-viewer") => {
            assert_eq!(body, json!({"token":"synthetic-viewer","ids":[0,3]}));
            Json(actor_fixture()).into_response()
        }
        _ => HttpStatus::UNAUTHORIZED.into_response(),
    }
}

async fn serve_actors() -> (String, tokio::task::JoinHandle<()>) {
    let api = Router::new()
        .route("/internal/identity/v1/metadata", get(metadata))
        .route(ACTORS_PATH, post(private_actors));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    (url, task)
}

async fn assert_access_denials(gateway: &GatewayIdentity, ids: &ActorIds) {
    for (token, expected) in [
        ("synthetic-no-role", IdentityError::Denied),
        ("synthetic-no-session", IdentityError::Unauthorized),
    ] {
        assert_eq!(gateway.audit_actors(ids, token).await.err(), Some(expected));
    }
}

#[tokio::test]
async fn relay_uses_pinned_node_and_private_auth_and_does_not_replace_viewer_proof() {
    let (url, server) = serve_actors().await;
    let service = ServiceToken::new("synthetic-private-service").unwrap();
    let gateway = GatewayIdentity::connect_at(&service, &url).await.unwrap();
    let ids = ActorIds::parse("0,3").unwrap();
    let actual = gateway
        .audit_actors(&ids, "synthetic-viewer")
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(actual).unwrap(), actor_fixture());
    assert_access_denials(&gateway, &ids).await;
    server.abort();
}
