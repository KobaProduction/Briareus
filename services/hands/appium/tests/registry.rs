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

async fn assert_metadata_edits(
    registry: &RegistryStore,
    http: &reqwest::Client,
    url: &str,
    token: &str,
    port: u16,
    state_root: &std::path::Path,
) {
    // Metadata-only updates do not need another WebDriver verification.
    let renamed = rename_without_probe(registry, http, url, token, port).await;
    rename_while_leased(registry, &renamed, state_root).await;
    assert_stale_metadata_rejected(http, url, token, &renamed).await;
}

async fn rename_without_probe(
    registry: &RegistryStore,
    http: &reqwest::Client,
    url: &str,
    token: &str,
    port: u16,
) -> Value {
    let mut renamed = configured("ready", port);
    renamed["device_name"] = json!("Friendly Android label");
    let response = http
        .put(url)
        .bearer_auth(token)
        .json(&json!({"revision":5,"profiles":[renamed.clone()],"verifications":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let snapshot: Value = response.json().await.unwrap();
    assert_eq!(snapshot["revision"], 6);
    assert_eq!(
        snapshot["profiles"][0]["device_name"],
        "Friendly Android label"
    );
    assert_eq!(registry.current().await.unwrap().revision, 6);
    renamed
}

async fn rename_while_leased(
    registry: &RegistryStore,
    renamed: &Value,
    state_root: &std::path::Path,
) {
    let path = state_root.join("metadata-lease.json");
    let sessions =
        Sessions::with_state_file(profiles(json!([renamed.clone()])), FakeFactory, path).unwrap();
    sessions.create("active-android", "ready").await.unwrap();
    let mut updated = renamed.clone();
    updated["device_name"] = json!("Renamed while active");
    assert_eq!(
        sessions
            .apply_profiles(6, profiles(json!([updated.clone()])), registry)
            .await
            .unwrap(),
        7
    );
    assert_retarget_denied(&sessions, registry, &updated).await;
    sessions.close("active-android", "ready").await.unwrap();
    let current = registry.current().await.unwrap();
    assert_eq!(current.revision, 7);
    assert_eq!(current.profiles[0].device_name, "Renamed while active");
}

async fn assert_retarget_denied(
    sessions: &Sessions<FakeFactory>,
    registry: &RegistryStore,
    current: &Value,
) {
    let mut retargeted = current.clone();
    retargeted["device_id"] = json!("emulator-9999");
    assert!(matches!(
        sessions
            .apply_profiles(7, profiles(json!([retargeted])), registry)
            .await,
        Err(Failure::Busy)
    ));
}

async fn assert_stale_metadata_rejected(
    http: &reqwest::Client,
    url: &str,
    token: &str,
    renamed: &Value,
) {
    let stale = http
        .put(url)
        .bearer_auth(token)
        .json(&json!({"revision":6,"profiles":[renamed.clone()],"verifications":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status().as_u16(), 409);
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
    let (registry, first_snapshot) = RegistryStore::from_env().await.unwrap();
    assert_eq!(first_snapshot.revision, 1);
    assert!(first_snapshot.profiles.is_empty());
    assert_eq!(registry.update(1, &one).await.unwrap(), 2);
    let reservations = tmp.path().join("reservations.json");
    let sessions = Sessions::with_state_file(one, FakeFactory, reservations.clone()).unwrap();
    sessions.create("lease-a", "first").await.unwrap();
    let moved = profiles(json!([configured("first", 4724)]));
    assert!(matches!(
        sessions.apply_profiles(2, moved, &registry).await,
        Err(Failure::Busy)
    ));
    assert_eq!(registry.current().await.unwrap().revision, 2);
    let second = configured("second", 4725);
    let both = profiles(json!([first.clone(), second]));
    assert_eq!(
        sessions.apply_profiles(2, both, &registry).await.unwrap(),
        3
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
            .apply_profiles(3, profiles(json!([first.clone()])), &registry)
            .await,
        Err(Failure::Busy)
    ));
    sessions.close("lease-b", "second").await.unwrap();
    sessions.close("lease-a", "first").await.unwrap();
    assert!(matches!(
        sessions
            .apply_profiles(2, profiles(json!([first.clone()])), &registry)
            .await,
        Err(Failure::Conflict)
    ));
    assert_eq!(
        sessions
            .apply_profiles(3, profiles(json!([])), &registry)
            .await
            .unwrap(),
        4
    );
    assert_eq!(sessions.list_profiles()["profiles"], json!([]));
    drop(sessions);
    // Reopening the owned registry must not recreate removed profiles.
    let (_, current) = RegistryStore::from_env().await.unwrap();
    assert_eq!(current.revision, 4);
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
    let management = Management::new(registry.clone(), live.clone());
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
            .json(&json!({"revision": 4, "profiles": [configured("first", 4723)]}))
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
        4
    );
    // Neither a private caller nor a stale registry revision may insert a
    // device without successful real W3C creation, UI read and deletion.
    let unverified = http
        .put(&url)
        .bearer_auth(token)
        .json(&json!({"revision":4,"profiles":[configured("first",4723)]}))
        .send()
        .await
        .unwrap();
    assert_eq!(unverified.status().as_u16(), 422);
    assert_eq!(registry.current().await.unwrap().revision, 4);

    let status_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let status_port = status_listener.local_addr().unwrap().port();
    let status_server = tokio::spawn(async move {
        axum::serve(
            status_listener,
            axum::Router::new()
                .route(
                    "/status",
                    axum::routing::get(|| async { axum::Json(json!({"value":{"ready":true}})) }),
                )
                .route(
                    "/session",
                    axum::routing::post(|| async {
                        axum::Json(
                            json!({"value":{"sessionId":"fixture-verify-1","capabilities":{}}}),
                        )
                    }),
                )
                .route(
                    "/session/{id}/source",
                    axum::routing::get(|| async {
                        axum::Json(json!({"value":"<hierarchy><node /></hierarchy>"}))
                    }),
                )
                .route(
                    "/session/{id}",
                    axum::routing::delete(|| async { axum::Json(json!({"value":null})) }),
                ),
        )
        .await
        .unwrap();
    });
    let candidate = configured("ready", status_port);
    let verify_url = url.replace(MANAGEMENT_PATH, briareus_appium::registry::VERIFY_PATH);
    let forbidden = http
        .post(&verify_url)
        .json(&json!({"revision":4,"profile":candidate}))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status().as_u16(), 401);
    let accepted = http
        .post(&verify_url)
        .bearer_auth(token)
        .json(&json!({"revision":4,"profile":candidate}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status().as_u16(), 200);
    let result: Value = accepted.json().await.unwrap();
    assert_eq!(result["ready"], true);
    let proof = result["proof"]
        .as_str()
        .expect("bounded verification proof");
    assert!(
        !registry
            .probe_reserved(profiles(json!([candidate.clone()])).get("ready").unwrap())
            .await
            .unwrap()
    );
    let mut tampered = candidate.clone();
    tampered["app_id"] = json!("com.android.calculator");
    let invalid_proof = http
        .put(&url)
        .bearer_auth(token)
        .json(&json!({"revision":4,"profiles":[tampered],
            "verifications":[{"id":"ready","proof":proof}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_proof.status().as_u16(), 422);
    assert_eq!(registry.current().await.unwrap().revision, 4);
    let mut renamed_after_probe = candidate.clone();
    renamed_after_probe["device_name"] = json!("Edited after successful probe");
    let changed = http
        .put(&url)
        .bearer_auth(token)
        .json(&json!({"revision":4,"profiles":[renamed_after_probe],
            "verifications":[{"id":"ready","proof":proof}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status().as_u16(), 200);
    assert_eq!(live.list_profiles()["profiles"][0]["profile_id"], "ready");
    let readiness_url = format!(
        "http://{}{}?profile_id=ready",
        url.trim_start_matches("http://").split('/').next().unwrap(),
        STATUS_PATH
    );
    let status = http
        .get(&readiness_url)
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(status.status().as_u16(), 200);
    assert_eq!(
        status.json::<Value>().await.unwrap(),
        json!({"profile_id":"ready","ready":true})
    );
    let stale = http
        .put(&url)
        .bearer_auth(token)
        .json(&json!({"revision":4,"profiles":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status().as_u16(), 409);
    // A server whose /status responds but actual W3C session creation fails
    // cannot be saved. Keep a durable device fence on an ambiguous 500.
    let failing_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let failing_port = failing_listener.local_addr().unwrap().port();
    let failing_server = tokio::spawn(async move {
        axum::serve(
            failing_listener,
            axum::Router::new()
                .route(
                    "/status",
                    axum::routing::get(|| async { axum::Json(json!({"value":{"ready":true}})) }),
                )
                .route(
                    "/session",
                    axum::routing::post(|| async {
                        (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            axum::Json(json!({"value":{"error":"session not created"}})),
                        )
                    }),
                ),
        )
        .await
        .unwrap()
    });
    let failed = configured("failing", failing_port);
    let fail = http
        .post(&verify_url)
        .bearer_auth(token)
        .json(&json!({"revision":5,"profile":failed}))
        .send()
        .await
        .unwrap();
    assert_eq!(fail.status().as_u16(), 200);
    assert_eq!(
        fail.json::<Value>().await.unwrap(),
        json!({"ready":false,"proof":null})
    );
    assert!(
        registry
            .probe_reserved(profiles(json!([failed.clone()])).get("failing").unwrap())
            .await
            .unwrap()
    );
    let retry = http
        .post(&verify_url)
        .bearer_auth(token)
        .json(&json!({"revision":5,"profile":failed}))
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status().as_u16(), 409);
    assert_eq!(registry.current().await.unwrap().revision, 5);
    // Metadata changes remain safe even while a device session is reserved.
    assert_metadata_edits(&registry, &http, &url, token, status_port, tmp.path()).await;
    failing_server.abort();
    status_server.abort();
    server.abort();
}
