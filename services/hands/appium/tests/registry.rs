//! Owner-managed registry: durable revisions and live reload with fenced leases.
use briareus_appium::{
    Error,
    profiles::{Profile, Profiles},
    registry::{Failure, MANAGEMENT_PATH, Management, RegistryStore, STATUS_PATH, VERIFY_PATH},
    sessions::{Client, Factory, Sessions},
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::sync::Arc;

const TOKEN: &str = "fixture-shared-briareus-service-token-00000000001";

struct FakeFactory;
struct FakeClient;
impl Client for FakeClient {
    async fn create(&mut self) -> Result<CallToolResult, Error> {
        Ok(CallToolResult::structured(json!({"ok":true})))
    }
    async fn operate(
        &mut self,
        _: briareus_appium::profiles::Operation,
    ) -> Result<CallToolResult, Error> {
        Ok(CallToolResult::structured(json!({"ok":true})))
    }
    async fn delete(&mut self) -> Result<CallToolResult, Error> {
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

struct LifecycleFixture {
    registry: RegistryStore,
    sessions: Sessions<FakeFactory>,
    reservations: std::path::PathBuf,
    first: Value,
}

impl LifecycleFixture {
    async fn start(registry: RegistryStore, root: &std::path::Path) -> Self {
        let first = configured("first", 4723);
        let initial = profiles(json!([first.clone()]));
        assert_eq!(registry.update(1, &initial).await.unwrap(), 2);
        let reservations = root.join("reservations.json");
        let sessions =
            Sessions::with_state_file(initial, FakeFactory, reservations.clone()).unwrap();
        sessions.create("lease-a", "first").await.unwrap();
        Self {
            registry,
            sessions,
            reservations,
            first,
        }
    }

    async fn assert_active_target_is_immutable(&self) {
        let moved = profiles(json!([configured("first", 4724)]));
        assert!(matches!(
            self.sessions.apply_profiles(2, moved, &self.registry).await,
            Err(Failure::Busy)
        ));
        assert_eq!(self.registry.current().await.unwrap().revision, 2);
    }

    async fn add_second_profile(&self) {
        let second = configured("second", 4725);
        let both = profiles(json!([self.first.clone(), second]));
        assert_eq!(
            self.sessions
                .apply_profiles(2, both, &self.registry)
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            self.sessions.list_profiles()["profiles"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    async fn assert_second_lease_blocks_removal(&self) {
        self.sessions.create("lease-b", "second").await.unwrap();
        self.assert_active_removal_is_blocked().await;
        self.sessions.close("lease-b", "second").await.unwrap();
    }

    async fn assert_active_catalog_changes(&self) {
        self.add_second_profile().await;
        self.assert_second_lease_blocks_removal().await;
        self.sessions.close("lease-a", "first").await.unwrap();
    }

    async fn assert_active_removal_is_blocked(&self) {
        assert!(matches!(
            self.sessions
                .apply_profiles(3, profiles(json!([self.first.clone()])), &self.registry)
                .await,
            Err(Failure::Busy)
        ));
    }

    async fn assert_stale_revision_conflicts(&self) {
        assert!(matches!(
            self.sessions
                .apply_profiles(2, profiles(json!([self.first.clone()])), &self.registry)
                .await,
            Err(Failure::Conflict)
        ));
    }

    async fn remove_released_profiles(&self) {
        assert_eq!(
            self.sessions
                .apply_profiles(3, profiles(json!([])), &self.registry)
                .await
                .unwrap(),
            4
        );
        assert_eq!(self.sessions.list_profiles()["profiles"], json!([]));
    }

    async fn assert_reopened_state(self) {
        let Self {
            sessions,
            reservations,
            ..
        } = self;
        drop(sessions);
        let (_, current) = RegistryStore::from_env().await.unwrap();
        assert_eq!(current.revision, 4);
        assert!(current.profiles.is_empty());
        let restored =
            Sessions::with_state_file(profiles(json!([])), FakeFactory, reservations).unwrap();
        assert_eq!(restored.list_profiles()["profiles"], json!([]));
    }

    async fn finish(self) {
        self.assert_stale_revision_conflicts().await;
        self.remove_released_profiles().await;
        self.assert_reopened_state().await;
    }
}

struct ManagementHarness {
    registry: RegistryStore,
    live: Arc<Sessions<briareus_appium::engine::HttpFactory>>,
    http: reqwest::Client,
    url: String,
    token: &'static str,
    state_root: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

fn live_sessions() -> Arc<Sessions<briareus_appium::engine::HttpFactory>> {
    Arc::new(Sessions::new(
        profiles(json!([])),
        briareus_appium::engine::HttpFactory,
    ))
}

fn management_router(
    registry: RegistryStore,
    live: Arc<Sessions<briareus_appium::engine::HttpFactory>>,
) -> axum::Router {
    Management::new(registry, live).router(TOKEN).unwrap()
}

async fn serve_management(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}{}",
        listener.local_addr().unwrap(),
        MANAGEMENT_PATH
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

impl ManagementHarness {
    async fn start(registry: RegistryStore) -> Self {
        let state_root = tempfile::tempdir().unwrap();
        let live = live_sessions();
        let app = management_router(registry.clone(), live.clone());
        let (url, server) = serve_management(app).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        Self {
            registry,
            live,
            http,
            url,
            token: TOKEN,
            state_root,
            server,
        }
    }

    fn endpoint(&self, path: &str) -> String {
        self.url.replace(MANAGEMENT_PATH, path)
    }

    async fn put(&self, body: Value) -> reqwest::Response {
        self.http
            .put(&self.url)
            .bearer_auth(self.token)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn assert_missing_credentials_are_rejected(&self) {
        let read = self.http.get(&self.url).send().await.unwrap();
        assert_eq!(read.status().as_u16(), 401);
        let write = self
            .http
            .put(&self.url)
            .json(&json!({"revision":4,"profiles":[configured("first",4723)]}))
            .send()
            .await
            .unwrap();
        assert_eq!(write.status().as_u16(), 401);
    }

    async fn assert_wrong_token_is_rejected(&self) {
        let response = self
            .http
            .get(&self.url)
            .bearer_auth("unrelated-service-token")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 401);
    }

    async fn assert_authorized_read(&self) {
        let response = self
            .http
            .get(&self.url)
            .bearer_auth(self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(response.json::<Value>().await.unwrap()["revision"], 4);
    }

    async fn assert_authorization(&self) {
        self.assert_missing_credentials_are_rejected().await;
        self.assert_wrong_token_is_rejected().await;
        self.assert_authorized_read().await;
    }

    async fn assert_unverified_profile_is_rejected(&self) {
        let response = self
            .put(json!({"revision":4,"profiles":[configured("first",4723)]}))
            .await;
        assert_eq!(response.status().as_u16(), 422);
        assert_eq!(self.registry.current().await.unwrap().revision, 4);
    }

    async fn post_verification(&self, request: &Value) -> reqwest::Response {
        self.http
            .post(self.endpoint(VERIFY_PATH))
            .bearer_auth(self.token)
            .json(request)
            .send()
            .await
            .unwrap()
    }

    async fn assert_probe_released(&self, candidate: &Value) {
        let profile = profiles(json!([candidate.clone()]));
        assert!(
            !self
                .registry
                .probe_reserved(profile.get("ready").unwrap())
                .await
                .unwrap()
        );
    }

    async fn verify_candidate(&self, revision: i64, candidate: &Value) -> String {
        let request = json!({"revision":revision,"profile":candidate});
        let response = self.post_verification(&request).await;
        assert_eq!(response.status().as_u16(), 200);
        let result: Value = response.json().await.unwrap();
        assert_eq!(result["ready"], true);
        self.assert_probe_released(candidate).await;
        result["proof"]
            .as_str()
            .expect("bounded verification proof")
            .to_owned()
    }

    async fn assert_proof_rejects_retargeting(&self, candidate: &Value, proof: &str) {
        let mut tampered = candidate.clone();
        tampered["app_id"] = json!("com.android.calculator");
        let response = self
            .put(json!({"revision":4,"profiles":[tampered],
            "verifications":[{"id":"ready","proof":proof}]}))
            .await;
        assert_eq!(response.status().as_u16(), 422);
        assert_eq!(self.registry.current().await.unwrap().revision, 4);
    }

    async fn save_verified_display_name(&self, candidate: &Value, proof: &str) {
        let mut renamed = candidate.clone();
        renamed["device_name"] = json!("Edited after successful probe");
        let response = self
            .put(json!({"revision":4,"profiles":[renamed],
            "verifications":[{"id":"ready","proof":proof}]}))
            .await;
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(
            self.live.list_profiles()["profiles"][0]["profile_id"],
            "ready"
        );
    }

    async fn assert_readiness(&self) {
        let url = format!("{}?profile_id=ready", self.endpoint(STATUS_PATH));
        let response = self
            .http
            .get(url)
            .bearer_auth(self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"profile_id":"ready","ready":true})
        );
    }

    async fn assert_stale_revision(&self) {
        let response = self.put(json!({"revision":4,"profiles":[]})).await;
        assert_eq!(response.status().as_u16(), 409);
    }

    async fn assert_probe_retained(&self, candidate: &Value, id: &str) {
        let profile = profiles(json!([candidate.clone()]));
        assert!(
            self.registry
                .probe_reserved(profile.get(id).unwrap())
                .await
                .unwrap()
        );
    }

    async fn assert_probe_retry_conflicts(&self, request: &Value) {
        let retry = self.post_verification(request).await;
        assert_eq!(retry.status().as_u16(), 409);
        assert_eq!(self.registry.current().await.unwrap().revision, 5);
    }

    async fn assert_failed_probe_is_fenced(&self, port: u16) {
        let failed = configured("failing", port);
        let request = json!({"revision":5,"profile":failed});
        let response = self.post_verification(&request).await;
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"ready":false,"proof":null})
        );
        self.assert_probe_retained(&request["profile"], "failing")
            .await;
        self.assert_probe_retry_conflicts(&request).await;
    }

    async fn rename_without_probe(&self, port: u16) -> Value {
        let mut renamed = configured("ready", port);
        renamed["device_name"] = json!("Friendly Android label");
        let response = self
            .put(json!({"revision":5,"profiles":[renamed.clone()],"verifications":[]}))
            .await;
        assert_eq!(response.status().as_u16(), 200);
        let snapshot: Value = response.json().await.unwrap();
        assert_eq!(snapshot["revision"], 6);
        assert_eq!(
            snapshot["profiles"][0]["device_name"],
            "Friendly Android label"
        );
        assert_eq!(self.registry.current().await.unwrap().revision, 6);
        renamed
    }

    async fn assert_active_metadata_update(
        &self,
        sessions: &Sessions<FakeFactory>,
        updated: &Value,
    ) {
        assert_eq!(
            sessions
                .apply_profiles(6, profiles(json!([updated.clone()])), &self.registry)
                .await
                .unwrap(),
            7
        );
    }

    async fn assert_registry_revision_after_close(&self) {
        let current = self.registry.current().await.unwrap();
        assert_eq!(current.revision, 7);
        assert_eq!(current.profiles[0].device_name, "Renamed while active");
    }

    async fn rename_while_leased(&self, renamed: &Value) {
        let path = self.state_root.path().join("metadata-lease.json");
        let sessions =
            Sessions::with_state_file(profiles(json!([renamed.clone()])), FakeFactory, path)
                .unwrap();
        sessions.create("active-android", "ready").await.unwrap();
        let mut updated = renamed.clone();
        updated["device_name"] = json!("Renamed while active");
        self.assert_active_metadata_update(&sessions, &updated)
            .await;
        self.assert_retarget_denied(&sessions, &updated).await;
        sessions.close("active-android", "ready").await.unwrap();
        self.assert_registry_revision_after_close().await;
    }

    async fn assert_retarget_denied(&self, sessions: &Sessions<FakeFactory>, current: &Value) {
        let mut retargeted = current.clone();
        retargeted["device_id"] = json!("emulator-9999");
        assert!(matches!(
            sessions
                .apply_profiles(7, profiles(json!([retargeted])), &self.registry)
                .await,
            Err(Failure::Busy)
        ));
    }

    async fn assert_stale_metadata_rejected(&self, renamed: &Value) {
        let response = self
            .put(json!({"revision":6,"profiles":[renamed.clone()],"verifications":[]}))
            .await;
        assert_eq!(response.status().as_u16(), 409);
    }

    async fn assert_metadata_edits(&self, port: u16) {
        let renamed = self.rename_without_probe(port).await;
        self.rename_while_leased(&renamed).await;
        self.assert_stale_metadata_rejected(&renamed).await;
    }
}

async fn ready_status() -> axum::Json<Value> {
    axum::Json(json!({"value":{"ready":true}}))
}

async fn ready_session() -> axum::Json<Value> {
    axum::Json(json!({"value":{"sessionId":"fixture-verify-1","capabilities":{}}}))
}

async fn ready_source() -> axum::Json<Value> {
    axum::Json(json!({"value":"<hierarchy><node /></hierarchy>"}))
}

async fn deleted_session() -> axum::Json<Value> {
    axum::Json(json!({"value":null}))
}

fn ready_probe_router() -> axum::Router {
    axum::Router::new()
        .route("/status", axum::routing::get(ready_status))
        .route("/session", axum::routing::post(ready_session))
        .route("/session/{id}/source", axum::routing::get(ready_source))
        .route("/session/{id}", axum::routing::delete(deleted_session))
}

async fn start_ready_probe_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server =
        tokio::spawn(async move { axum::serve(listener, ready_probe_router()).await.unwrap() });
    (port, server)
}

async fn start_failing_probe_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = axum::Router::new()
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
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (port, server)
}

async fn run_session_registry_contract(registry: RegistryStore, root: &std::path::Path) {
    let lifecycle = LifecycleFixture::start(registry, root).await;
    lifecycle.assert_active_target_is_immutable().await;
    lifecycle.assert_active_catalog_changes().await;
    lifecycle.finish().await;
}

async fn run_management_contract(registry: RegistryStore) {
    let harness = ManagementHarness::start(registry).await;
    harness.assert_authorization().await;
    harness.assert_unverified_profile_is_rejected().await;
    let (ready_port, ready_server) = start_ready_probe_server().await;
    let candidate = configured("ready", ready_port);
    let proof = harness.verify_candidate(4, &candidate).await;
    harness
        .assert_proof_rejects_retargeting(&candidate, &proof)
        .await;
    harness.save_verified_display_name(&candidate, &proof).await;
    harness.assert_readiness().await;
    harness.assert_stale_revision().await;
    let (failed_port, failed_server) = start_failing_probe_server().await;
    harness.assert_failed_probe_is_fenced(failed_port).await;
    harness.assert_metadata_edits(ready_port).await;
    failed_server.abort();
    ready_server.abort();
    harness.server.abort();
}

fn configure_test_database(root: &std::path::Path) {
    unsafe {
        std::env::set_var("DEPLOYMENT_ENVIRONMENT", "test");
        std::env::set_var("APPIUM_DATABASE_BACKEND", "sqlite");
        std::env::set_var("APPIUM_SQLITE_PATH", root.join("appium.sqlite"));
    }
}

async fn run_registry_contract() {
    let tmp = tempfile::tempdir().unwrap();
    configure_test_database(tmp.path());
    let (registry, initial) = RegistryStore::from_env().await.unwrap();
    assert_eq!(initial.revision, 1);
    assert!(initial.profiles.is_empty());
    run_session_registry_contract(registry.clone(), tmp.path()).await;
    run_management_contract(registry).await;
}

#[tokio::test]
async fn profile_changes_are_live_durable_revisioned_and_never_steal_active_lease() {
    run_registry_contract().await;
}
