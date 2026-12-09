//! Owner-managed registry: durable revisions and live reload with fenced leases.
use briareus_appium::{
    Error,
    profiles::{Profile, Profiles},
    registry::{Failure, MANAGEMENT_PATH, Management, RegistryStore, STATUS_PATH},
    sessions::{Client, Factory, Sessions},
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::sync::Arc;

struct FakeFactory;
struct FakeClient;
impl Client for FakeClient {
    async fn call(&mut self, _: &'static str, _: Value) -> Result<CallToolResult, Error> {
        Ok(CallToolResult::structured(json!({"ok":true})))
    }
    async fn stop(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
impl Factory for FakeFactory {
    type Client = FakeClient;
    async fn start(&self, _: &Profile) -> Result<Self::Client, Error> {
        Ok(FakeClient)
    }
}
fn profiles(value: Value) -> Profiles {
    Profiles::parse(&value.to_string()).unwrap()
}
fn configured(id: &str, port: u16) -> Value {
    json!({
        "id":id,"platform":"android","server_url":format!("http://127.0.0.1:{port}"),
        "device_id":format!("emulator-{port}"),"device_name":format!("Android {id}"),
        "app_id":"com.android.settings","activity":".Settings"
    })
}
#[tokio::test]
async fn profile_changes_are_live_durable_revisioned_and_never_steal_active_lease() {
    let tmp = tempfile::tempdir().unwrap();
    // Test-only source contract: production refuses SQLite unconditionally.
    unsafe {
        std::env::set_var("DEPLOYMENT_ENVIRONMENT", "test");
        std::env::set_var("APPIUM_DATABASE_BACKEND", "sqlite");
        std::env::set_var("APPIUM_SQLITE_PATH", tmp.path().join("appium.sqlite"));
    }
    let first = configured("first", 4723);
    let one = profiles(json!([first.clone()]));
    let (registry, first_snapshot) = RegistryStore::from_env(&one).await.unwrap();
    assert_eq!(first_snapshot.revision, 1);
    assert_eq!(first_snapshot.profiles.len(), 1);
    let reservations = tmp.path().join("reservations.json");
    let sessions = Sessions::with_state_file(one, FakeFactory, reservations.clone()).unwrap();
    sessions.create("lease-a", "first").await.unwrap();
    let moved = profiles(json!([configured("first", 4724)]));
    assert!(matches!(
        sessions.apply_profiles(1, moved, &registry).await,
        Err(Failure::Busy)
    ));
    assert_eq!(registry.current().await.unwrap().revision, 1);
    let second = configured("second", 4725);
    let both = profiles(json!([first.clone(), second]));
    assert_eq!(
        sessions.apply_profiles(1, both, &registry).await.unwrap(),
        2
    );
    assert_eq!(
        sessions.list_profiles()["profiles"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    sessions.create("lease-b", "second").await.unwrap();
    assert!(matches!(
        sessions
            .apply_profiles(2, profiles(json!([first.clone()])), &registry)
            .await,
        Err(Failure::Busy)
    ));
    sessions.close("lease-b", "second").await.unwrap();
    sessions.close("lease-a", "first").await.unwrap();
    assert!(matches!(
        sessions
            .apply_profiles(1, profiles(json!([first.clone()])), &registry)
            .await,
        Err(Failure::Conflict)
    ));
    assert_eq!(
        sessions
            .apply_profiles(2, profiles(json!([])), &registry)
            .await
            .unwrap(),
        3
    );
    assert_eq!(sessions.list_profiles()["profiles"], json!([]));
    drop(sessions);
    // The operator's static import file still has the old device. No reimport.
    let (_, current) = RegistryStore::from_env(&profiles(json!([first])))
        .await
        .unwrap();
    assert_eq!(current.revision, 3);
    assert!(current.profiles.is_empty());
    let restored =
        Sessions::with_state_file(profiles(json!([])), FakeFactory, reservations).unwrap();
    assert_eq!(restored.list_profiles()["profiles"], json!([]));

    // The administrative HTTP endpoint has its own bearer gate; after a
    // successful revisioned update the same live sessions see the new device.
    let live = Arc::new(Sessions::new(
        profiles(json!([])),
        briareus_appium::engine::HttpFactory,
    ));
    let management = Management {
        store: registry.clone(),
        sessions: live.clone(),
    };
    let token = "fixture-shared-briareus-service-token-00000000001";
    let app = management.router(token).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}{}",
        listener.local_addr().unwrap(),
        MANAGEMENT_PATH
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    assert_eq!(http.get(&url).send().await.unwrap().status().as_u16(), 401);
    assert_eq!(
        http.get(&url)
            .bearer_auth("unrelated-service-token")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        http.put(&url)
            .json(&json!({"revision": 3, "profiles": [configured("first", 4723)]}))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    let authorized = http.get(&url).bearer_auth(token).send().await.unwrap();
    assert_eq!(authorized.status().as_u16(), 200);
    assert_eq!(
        authorized.json::<serde_json::Value>().await.unwrap()["revision"],
        3
    );
    let changed = http
        .put(&url)
        .bearer_auth(token)
        .json(&json!({"revision": 3, "profiles": [configured("first", 4723)]}))
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status().as_u16(), 200);
    assert_eq!(live.list_profiles()["profiles"][0]["profile_id"], "first");
    assert_eq!(
        http.put(&url)
            .bearer_auth(token)
            .json(&json!({"revision": 3, "profiles": []}))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );
    let status_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let status_port = status_listener.local_addr().unwrap().port();
    let status_server = tokio::spawn(async move {
        axum::serve(
            status_listener,
            axum::Router::new().route(
                "/status",
                axum::routing::get(|| async { axum::Json(json!({"value":{"ready":true}})) }),
            ),
        )
        .await
        .unwrap()
    });
    let readiness_url = format!(
        "http://{}{}?profile_id=ready",
        url.trim_start_matches("http://").split('/').next().unwrap(),
        STATUS_PATH
    );
    assert_eq!(
        http.get(&readiness_url)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        http.get(format!(
            "{}?profile_id=unknown",
            readiness_url.split('?').next().unwrap()
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        422
    );
    let changed = http
        .put(&url)
        .bearer_auth(token)
        .json(&json!({"revision": 4, "profiles": [configured("ready", status_port)]}))
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status().as_u16(), 200);
    let status = http
        .get(&readiness_url)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(status.status().as_u16(), 200);
    assert_eq!(
        status.json::<serde_json::Value>().await.unwrap(),
        json!({"profile_id":"ready","ready":true})
    );
    status_server.abort();
    server.abort();
}
