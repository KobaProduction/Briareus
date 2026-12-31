use super::*;
use crate::{
    panel::feed,
    projection::{candidates, delivered},
};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) const ID: &str = "a9525fb9-eed5-4148-87cb-ba69589757a0";
pub(crate) struct Directory {
    origin: String,
    available: bool,
    policy: WaylaneRuntimePolicy,
    reads: AtomicUsize,
    change_on_read: Option<usize>,
}
impl WayLaneDirectory for Directory {
    async fn profile(&self, _: &ResolvedAccount) -> Result<WaylaneRuntimePolicy> {
        let read = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
        let mut policy = self.policy.clone();
        if self.change_on_read == Some(read) {
            policy.revision += 1;
        }
        Ok(policy)
    }
}
impl AccountDirectory for Directory {
    fn provider(&self) -> &str {
        "waylane"
    }
    async fn sources(&self) -> std::result::Result<Value, HandError> {
        if !self.available {
            return Err(HandError::AccountUnavailable);
        }
        Ok(
            json!({"sources":[{"id":ID,"alias":"test","enabled":true,"ca_cert_pem":"private","external_id":"private"},{"id":"other","enabled":false}]}),
        )
    }
    async fn resolve(&self, id: &str) -> std::result::Result<ResolvedAccount, HandError> {
        if id != ID || !self.available {
            return Err(HandError::AccountUnavailable);
        }
        Ok(ResolvedAccount {
            id: ID.into(),
            alias: "test".into(),
            provider: "waylane".into(),
            auth_type: "waylane_api_key".into(),
            base_url: self.origin.clone(),
            credential: "private-test-key".into(),
            enabled: true,
            verify_tls: true,
            ca_cert_pem: None,
            created_at: String::new(),
            updated_at: "revision-one".into(),
            external_id: Some(ID.into()),
        })
    }
}
fn profile(updated: &str, origin: &str) -> WaylaneRuntimePolicy {
    let device = json!({"subscription_uuid":ID,"feed_origin":origin,"hwid":"private-test-hwid",
        "user_agent":"TestAgent","allow_registration":true});
    serde_json::from_value(json!({
        "revision": 1, "updated_at":updated,
        "nodes":{(ID):["reconnect","rename","assign_xray"]},
        "test":device, "devices":{"mobile":device}
    }))
    .unwrap()
}

fn nodes() -> Router {
    Router::new()
        .route(
            "/api/node-registry/nodes/{node}",
            get(|| async { Json(json!({"node_uuid":ID})) }),
        )
        .route(
            "/api/node-registry/nodes/{node}/operation",
            get(|| async { Json(json!({"generation":2,"status":"idle"})) }).post(
                |Json(data): Json<Value>| async move {
                    assert_eq!(data, json!({"action":"reconnect","expected_generation":2}));
                    Json(json!({"generation":3,"status":"pending","token":"private"}))
                },
            ),
        )
}
async fn xray_status() -> Json<Value> {
    Json(
        json!({"configured":true,"generation":2,"applied_generation":2,
        "runtime_status":"error","last_error":"private upstream error",
        "image_version":"1.0","source_core_id":7}),
    )
}

fn runtimes() -> Router {
    Router::new()
        .route("/api/node-registry/nodes/{node}/xray", get(xray_status))
        .route(
            "/api/node-registry/nodes/{node}/blazecore",
            get(|| async { Json(json!({"configured":false})) }),
        )
        .route(
            "/api/node-registry/nodes/{node}/runtime/latency",
            axum::routing::post(|| async {
                Json(json!({"measurements":[{"tag":"test","delay_ms":12}]}))
            }),
        )
}
fn documents() -> Router {
    Router::new()
        .route("/api/core-configurations/blazecore/catalog-page",get(|u:axum::http::Uri|async move{
            assert_eq!(u.query(), Some("compatibility=true&limit=50&offset=1"));
            Json(json!({"items":[{"id":ID,"revision":3,"xray_compatible":true}],"next_offset":2}))
        }))
        .route("/api/core-configurations/blazecore/{id}",get(|u:axum::http::Uri|async move{
            assert_eq!(u.query(), Some("compatibility=true"));
            Json(json!({"id":ID,"revision":3,"xray_compatible":false}))
        }))
}

async fn subscription_detail() -> Json<Value> {
    Json(json!({"uuid":ID,"note":"private","group_ids":[1],"technical_status":"active"}))
}

async fn subscription_devices_fixture() -> Json<Value> {
    Json(json!({"count":1,"devices":[{"hwid":"private","device_os":"Linux"}]}))
}

fn subscriptions(allowed: bool) -> Router {
    Router::new()
        .route("/api/subscriptions/{id}", get(subscription_detail))
        .route(
            "/api/subscriptions/{id}/devices",
            get(subscription_devices_fixture),
        )
        .route(
            "/api/subscriptions",
            get(move || async move {
                if !allowed {
                    return Err(StatusCode::FORBIDDEN);
                }
                Ok(Json(json!({"items":[{"uuid":ID}],"total":1})))
            }),
        )
}
fn feeds(origin: String) -> Router {
    Router::new()
        .route("/api/subscriptions/{id}/link", get(move || {
            let origin = origin.clone();
            async move { Json(json!({"subscription_uuid":ID,"url":format!("{origin}/feed/private")})) }
        }))
        .route("/feed/private", get(|h: HeaderMap|async move{
            assert!(!h.contains_key("x-api-key"));
            assert!(!h.contains_key("authorization"));
            assert_eq!(h["x-hwid"],"private-test-hwid");
            assert_eq!(h["user-agent"],"TestAgent");
            Json(json!({"outbounds":[{"type":"trojan","server":"host.example","password":"private"}]}))
        }))
}

async fn admin(h: HeaderMap) -> Json<Value> {
    assert_eq!(h["X-Api-Key"], "private-test-key");
    assert!(!h.contains_key("authorization"));
    Json(json!({"id":10,"role":{"permissions":{
        "subscriptions":{"read":{"scope":1}},
        "nodes":{"read":true,"reconnect":true,"stats":true,"update_core":true},
        "cores":{"read":true},"hwids":{"read":true}
    }}}))
}
fn fixture_routes(origin: String, enabled: bool) -> Router {
    Router::new()
        .route("/api/admin", get(admin))
        .route(
            "/api/cores",
            get(|| async {
                Json(json!({"cores":[{"id":1,"name":"test","config":{"password":"private"}}]}))
            }),
        )
        .merge(nodes())
        .merge(runtimes())
        .merge(documents())
        .merge(subscriptions(enabled))
        .merge(feeds(origin))
}

enum FixtureMode {
    ReadOnly,
    Granted,
}
fn fixture_policy(mode: &FixtureMode, origin: &str) -> WaylaneRuntimePolicy {
    if matches!(mode, FixtureMode::Granted) {
        profile("revision-one", origin)
    } else {
        WaylaneRuntimePolicy {
            updated_at: "revision-one".into(),
            ..Default::default()
        }
    }
}
async fn directory(available: bool, mode: FixtureMode) -> WayLaneApi<Directory> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let policy = fixture_policy(&mode, &origin);
    let app = fixture_routes(origin.clone(), matches!(mode, FixtureMode::Granted));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    WayLaneApi::new(Directory {
        origin,
        policy,
        available,
        reads: AtomicUsize::new(0),
        change_on_read: None,
    })
}

async fn fixture() -> WayLaneApi<Directory> {
    directory(true, FixtureMode::ReadOnly).await
}

pub(crate) async fn wire_fixture(available: bool) -> WayLaneApi<Directory> {
    directory(available, FixtureMode::Granted).await
}

#[tokio::test]
async fn api_key_and_secret_free_projections() {
    let api = fixture().await;
    let a = api.accounts().await.unwrap();
    assert_eq!(a["accounts"].as_array().unwrap().len(), 1);
    let grants = api
        .access(Account {
            account_id: ID.into(),
        })
        .await
        .unwrap();
    assert_eq!(grants["panel_grants"]["subscriptions"]["read"], "own");
    assert_eq!(grants["panel_grants"]["nodes"]["update"], "denied");
    assert!(!a.to_string().contains("private"));
    assert!(!grants.to_string().contains("private"));
}

#[tokio::test]
async fn cores_and_devices_hide_sensitive_fields() {
    let api = fixture().await;
    let cores = api
        .inventory(serde_json::from_value(json!({"account_id":ID,"resource":"xray"})).unwrap())
        .await
        .unwrap();
    assert_eq!(cores["items"][0]["id"], 1);
    let result = api
        .subscription_inspect(Inspect {
            account_id: ID.into(),
            subscription_uuid: None,
            include_devices: true,
            include_hosts: false,
        })
        .await
        .unwrap();
    assert_eq!(result["devices"]["items"][0]["device_os"], "Linux");
    assert!(!cores.to_string().contains("private"));
    assert!(!result.to_string().contains("private"));
}

#[tokio::test]
async fn forbidden_and_invalid_targets_fail_closed() {
    let api = fixture().await;
    let blocked = api
        .subscription_find(Find {
            account_id: ID.into(),
            uuid_prefix: "a952".into(),
            owner_id: None,
            offset: 0,
        })
        .await;
    assert!(matches!(blocked, Err(HandError::Forbidden)));
}

#[tokio::test]
async fn malformed_subscription_selector_is_rejected() {
    let api = fixture().await;
    let invalid = api
        .subscription_inspect(Inspect {
            account_id: ID.into(),
            subscription_uuid: Some("../link".into()),
            include_devices: false,
            include_hosts: false,
        })
        .await;
    assert!(matches!(invalid, Err(HandError::Invalid(_))));
}

#[tokio::test]
async fn registration_requires_a_device_grant() {
    let api = fixture().await;
    assert!(matches!(
        api.diagnose(Diagnose {
            account_id: ID.into(),
            device: None,
            confirm_device_registration: true
        })
        .await,
        Err(HandError::Forbidden)
    ));
}

#[tokio::test]
async fn feed_origin_must_match_operator_configuration() {
    assert!(matches!(
        feed(
            "https://other.invalid/sub/private",
            "https://one.invalid",
            "a",
            "b"
        )
        .await,
        Err(HandError::Configuration)
    ));
}

fn change(confirm: bool, generation: u32) -> Change {
    serde_json::from_value::<Change>(json!({"account_id":ID,"node_uuid":ID,"operation":"reconnect","expected_generation":generation,"confirm":confirm})).unwrap()
}

#[tokio::test]
async fn reconnect_requires_both_grants_current_revision_and_confirmation() {
    let mut api = fixture().await;
    assert!(matches!(
        api.node_change(change(true, 2)).await,
        Err(HandError::Forbidden)
    ));
    api.directory.policy = profile("stale", &api.directory.origin);
    assert!(matches!(
        api.node_change(change(true, 2)).await,
        Err(HandError::Forbidden)
    ));
    api.directory.policy = profile("revision-one", &api.directory.origin);
    let mut rename = change(true, 2);
    rename.action = Action::Rename;
    assert!(matches!(
        api.node_change(rename).await,
        Err(HandError::Forbidden)
    ));
}

#[tokio::test]
async fn reconnect_respects_generation_and_confirmation() {
    let api = wire_fixture(true).await;
    assert!(matches!(
        api.node_change(change(true, 1)).await,
        Err(HandError::UpstreamStatus(409))
    ));
    assert_eq!(
        api.node_change(change(false, 2)).await.unwrap()["preview"],
        true
    );
    let receipt = api.node_change(change(true, 2)).await.unwrap();
    assert_eq!(receipt["receipt"]["generation"], 3);
    assert!(!receipt.to_string().contains("private"));
}

#[test]
fn render_hints_never_claim_reachability() {
    let groups = json!({"groups":[{"id":1,"inbound_tags":["vpn"]}]});
    let hosts = json!([{"id":1,"inbound_tag":"vpn"},{"id":2,"inbound_tag":"other"},{"id":3,"inbound_tag":"vpn","is_disabled":true}]);
    let result = candidates(&json!({"group_ids":[1,2]}), &groups, &hosts).unwrap();
    assert_eq!(result["items"][0]["reason"], "group_match");
    assert_eq!(result["items"][1]["reason"], "unknown");
    assert_eq!(result["items"][2]["reason"], "disabled");
    assert_eq!(result["traffic_checked"], false);
    assert!(delivered(&json!([{"outbounds":[{"protocol":"freedom"}]}])).is_err());
    let feed=delivered(&json!([{"outbounds":[{"protocol":"vless","settings":{"vnext":[{"address":"example.test","users":[{"id":"private"}]}]}}]},
        {"outbounds":[{"type":"trojan","server":"one.example","password":"private"}]}])).unwrap();
    assert_eq!(feed["routes"][0]["engine"], "xray");
    assert_eq!(feed["routes"][1]["engine"], "sing_box");
    assert!(!feed.to_string().contains("private"));
}

#[tokio::test]
async fn revision_change_cancels_node_write_after_preflight() {
    let mut node = wire_fixture(true).await;
    node.directory.change_on_read = Some(2);
    let params = serde_json::from_value(json!({
        "account_id":ID,"node_uuid":ID,"operation":"reconnect",
        "confirm":true,"expected_generation":2
    }))
    .unwrap();
    assert!(matches!(
        node.node_change(params).await,
        Err(HandError::Forbidden)
    ));
}

#[tokio::test]
async fn revision_change_cancels_feed_request_after_preflight() {
    let mut feed = wire_fixture(true).await;
    feed.directory.change_on_read = Some(2);
    let params = Diagnose {
        account_id: ID.into(),
        device: None,
        confirm_device_registration: true,
    };
    assert!(matches!(
        feed.diagnose(params).await,
        Err(HandError::Forbidden)
    ));
}

#[tokio::test]
async fn assignment_rejects_stale_and_incompatible_documents() {
    let api = wire_fixture(true).await;
    let assign = |revision| {
        serde_json::from_value::<Change>(json!({
            "account_id":ID,"node_uuid":ID,"operation":"assign_xray","config_id":ID,
            "confirm":true,"expected_generation":2,"expected_revision":revision
        }))
        .unwrap()
    };
    assert!(matches!(
        api.node_change(assign(2)).await,
        Err(HandError::UpstreamStatus(409))
    ));
    assert!(matches!(
        api.node_change(assign(3)).await,
        Err(HandError::Invalid(_))
    ));
}
