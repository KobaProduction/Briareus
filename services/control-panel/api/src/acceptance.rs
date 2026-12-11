//! Real loopback HTTP/MCP/WebSocket integration. No production service or data.
use crate::{
    accounts::Accounts,
    admin::AdminState,
    crypto::CredentialCipher,
    database::{Database, DatabaseSettings},
    dependencies::{Directory, Hands},
    events::Events,
    files::Files,
    frontend_telemetry::Telemetry,
    identity::{GatewayIdentity, ServiceToken},
    internal::InternalState,
    policies::Policies,
    runtime,
    snapshots::Snapshots,
};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_service_discovery_rs::ServiceIdentity;
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

#[path = "../tests/native/schema_fixture.rs"]
mod schema_fixture;

const ORIGIN: &str = "https://panel.fixture.test";
const TOKEN: &str = "fixture-user";
const SKILL_PANEL_TOKEN: &str = "briareus-session.fixture";
const SERVICE: &str = "fixture-service";
const API: &str = "/admin/api";

async fn metadata(headers: HeaderMap) -> Response {
    assert_eq!(headers["host"], "gateway:8000");
    assert_eq!(headers["authorization"], format!("Bearer {SERVICE}"));
    Json(json!({"version":1,"node_id":"fixture-node","public_origin":ORIGIN})).into_response()
}
async fn verify(headers: HeaderMap, Json(v): Json<Value>) -> Response {
    assert_eq!(headers["authorization"], format!("Bearer {SERVICE}"));
    let token = v["token"].as_str().unwrap_or("");
    if token == "denied" {
        return StatusCode::FORBIDDEN.into_response();
    }
    if token != "fixture-short" && token != TOKEN && token != SKILL_PANEL_TOKEN {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"version":1,"node_id":"fixture-node","subject":"fixture-sub","username":"fixture","display_name":"Fixture User","roles":["fixture-node"],"expires_at":chrono::Utc::now().timestamp()+if token=="fixture-short"{2}else{120},"client_id":"fixture","scopes":["openid"]})).into_response()
}
fn fixture_job(id: &str) -> Value {
    json!({"job_id":id,"workspace_id":"fixture","label":"fixture","command":"true","cwd":"/workspace","interactive":false,"state":"completed","pid":null,"exit_code":0,"signal":null,"created_at":"2026-01-01T00:00:00Z","started_at":"2026-01-01T00:00:00Z","ended_at":"2026-01-01T00:00:01Z","duration_seconds":1.0,"output_bytes":20000,"output_truncated":false,"timeout_seconds":10.0})
}
#[derive(Clone, Default)]
struct ProviderFixture {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    idle: Arc<Mutex<f64>>,
}
impl ServerHandler for ProviderFixture {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let args = Value::Object(request.arguments.unwrap_or_default());
        self.calls.lock().await.push((name.clone(), args.clone()));
        let r = match name.as_str() {
            "project_session_settings" => {
                json!({"idle_timeout_seconds":*self.idle.lock().await,"auto_release_enabled":true,"source":"fixture"})
            }
            "set_project_idle_timeout" => {
                *self.idle.lock().await = args["idle_timeout_seconds"].as_f64().unwrap();
                json!({"idle_timeout_seconds":*self.idle.lock().await,"auto_release_enabled":true,"source":"fixture"})
            }
            "list_projects" => {
                json!({"projects":[{"project_id":"ghp_fixture","name":"Fixture","path":"/projects/team/Fixture","session":"active"}],"workers":[{"worker_index":0,"project_id":"ghp_fixture","running":true}]})
            }
            "project_session_info" => json!({"session":"active","project_id":args["project_id"]}),
            "list_project_files" => json!({"files":[]}),
            "list_active_programs" => json!({"programs":[{"name":"fixture.elf"}]}),
            "create_project" => json!({"project_id":"ghp_created","name":args["name"]}),
            "open_project" | "release_project_session" | "delete_project" => {
                json!({"project_id":args["project_id"],"ok":true})
            }
            "worker_heap_settings" | "set_worker_max_heap_mb" => {
                json!({"worker_index":args["worker_index"],"max_heap_mb":4096})
            }
            "set_worker_enabled" | "hard_stop_worker" | "start_worker" | "clear_worker_queue"
            | "recover_worker" => json!({"worker_index":args["worker_index"],"ok":true}),
            "get_action_count" => json!({"action_count":100}),
            "list_actions_enhanced" => {
                json!({"actions":(0..100).map(|i|json!({"address":format!("{i:04x}")})).collect::<Vec<_>>()})
            }
            "measure_action_documentation" => {
                json!({"results":args["addresses"].as_str().unwrap().split(',').map(|_|json!({"effective_score":80,"completeness_score":50,"has_custom_name":true})).collect::<Vec<_>>()})
            }
            "terminal_status" => {
                json!({"resources":{"available":true,"cpu_cores":2.0,"memory_bytes":1024,"pids_limit":100,"pids_current":10,"zombie_processes":0},"uid":1000,"gid":1000,"groups":[],"home":"/home/agent","workspace_root":"/workspace","shell":"/bin/sh","workspaces":1,"jobs":{},"disk":{"total_bytes":10000,"used_bytes":2000,"free_bytes":8000},"tools":{},"serial_devices":[],"ssh_public_keys":[],"git_configured":false})
            }
            "workspace_list" => {
                json!({"workspaces":[{"workspace_id":"fixture","path":"projects/fixture","modified_at":"2026-01-01T00:00:00Z","active_jobs":0}],"count":1})
            }
            "job_list" => {
                json!({"jobs":[fixture_job("fixture")],"count":1,"total":1,"offset":0,"limit":100,"truncated":false})
            }
            "job_status" | "job_cancel" => {
                fixture_job(args["job_id"].as_str().unwrap_or("fixture"))
            }
            "job_read" => {
                json!({"job_id":args["job_id"],"cursor":args["cursor"],"next_cursor":20000,"output":"fixture output","total_output_bytes":20000,"state":"completed","eof":true,"output_truncated":false})
            }
            "job_delete" => {
                json!({"job_id":args["job_id"],"deleted":true,"reason":"","freed_bytes":1})
            }
            "job_cleanup" => {
                json!({"dry_run":false,"older_than_hours":args["older_than_hours"],"job_ids":[],"count":0,"candidate_bytes":0,"freed_bytes":0,"reason":""})
            }
            "workspace_delete" => {
                json!({"workspace_id":args["workspace_id"],"deleted":true,"reason":"","freed_bytes":1})
            }
            "browser_status" => json!({"running":true,"pages":[{"page_id":"fixture-page"}]}),
            "browser_set_theme" => json!({"running":true,"color_scheme":args["color_scheme"]}),
            "browser_set_tab_policy" => json!({"running":true,"tab_policy":args}),
            "browser_set_viewport" => {
                json!({"page_id":args["page_id"],"viewport":{"width":args["width"],"height":args["height"]},"requested_viewport":{"width":args["width"],"height":args["height"]},"viewport_revision":1})
            }
            "browser_debug_target" => {
                json!({"page_id":args["page_id"],"target_id":"fixture-target","title":"Fixture","url":"https://example.test/"})
            }
            "browser_hard_stop" => json!({"stopped":true,"profile_preserved":true}),
            "browser_restart" => json!({"running":true}),
            _ => return Err(ErrorData::invalid_params("unexpected fixture call", None)),
        };
        Ok(CallToolResponse::Complete(CallToolResult::structured(r)))
    }
}
async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}
struct Fixture {
    root: tempfile::TempDir,
    db: Database,
    admin: AdminState,
    base: String,
    http: Client,
    active: Arc<Mutex<BTreeSet<String>>>,
    provider: ProviderFixture,
    skills_store: briareus_skills_registry::SkillStore,
    gateway_records: Arc<Mutex<Vec<Value>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

async fn migrate_fixture_schema(db: &Database) {
    db.migrate().await.unwrap();
    schema_fixture::restore_compat_tables(db).await;
}

impl Fixture {
    async fn start() -> Self {
        Self::start_at(None).await
    }
    async fn start_with_gateway() -> Self {
        let f = Self::start().await;
        f.prime_gateway().await;
        f
    }
    async fn prime_gateway(&self) {
        self.admin
            .publish(
                "gateway.calls",
                "snapshot",
                json!({"version":1,"records":[],"total_calls":0,"limit":100}),
            )
            .await;
    }
    async fn start_at(server: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = Database::connect(DatabaseSettings::Sqlite(root.path().join("db.sqlite")))
            .await
            .unwrap();
        migrate_fixture_schema(&db).await;
        let (authority, t1) = serve(
            Router::new()
                .route("/internal/identity/v1/metadata", get(metadata))
                .route("/internal/identity/v1/verify", post(verify)),
        )
        .await;
        let token = ServiceToken::new(SERVICE).unwrap();
        let identity = GatewayIdentity::connect_at(&token, &authority)
            .await
            .unwrap();
        let provider = ProviderFixture::default();
        *provider.idle.lock().await = 300.0;
        let (backend, t2) = serve(private_mcp_router(
            provider.clone(),
            ServiceIdentity::new("fixture", "Fixture", "svc").unwrap(),
            "fixture".into(),
            PrivateMcpSettings::from_csv(None, None),
        ))
        .await;
        let active = Arc::new(Mutex::new(BTreeSet::from([
            "server".into(),
            "ghidra".into(),
            "playwright".into(),
        ])));
        let directory = Directory::fixture(active.clone());
        let mock = format!("{backend}/mcp");
        let hands = Hands::fixture(directory.clone(), server.unwrap_or(&mock));
        let cipher = CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap();
        let accounts = Accounts::new(db.clone(), cipher.clone());
        let policies = Policies::new(db.clone(), cipher);
        let snapshots = Snapshots::new(db.clone());
        let files = Files::new(root.path().join("workspace"), 1024 * 1024).unwrap();
        let telemetry = Telemetry::new(&briareus_telemetry::TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-control-panel-api".into(),
            scope: "control-panel-api".into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap();
        let events = Events::local();
        let skills_db = briareus_skills_registry::database::Database::connect(
            briareus_skills_registry::database::DatabaseSettings::Sqlite(
                root.path().join("skills.sqlite"),
            ),
        )
        .await
        .unwrap();
        skills_db.initialize_empty().await.unwrap();
        skills_db.prepare_delegation().await.unwrap();
        let skills_store = briareus_skills_registry::SkillStore::new(skills_db);
        let (skills_origin, t4) =
            serve(briareus_skills_registry::routes::router(skills_store.clone(), SERVICE).unwrap())
                .await;
        // A separate management owner fixture; the real Grafana storage and
        // HTTP route are tested by the Hand's own contracts.
        let grafana_state = std::sync::Arc::new(tokio::sync::Mutex::new(
            briareus_grafana_policy::Policy::core_read_only(),
        ));
        let grafana_router=axum::Router::new().route(briareus_grafana_policy::MANAGEMENT_PATH,
            axum::routing::get({
                let state=grafana_state.clone();
                move |headers:axum::http::HeaderMap| {
                    let state=state.clone();
                    async move {
                        use axum::response::IntoResponse;
                        if headers.get("authorization").and_then(|v|v.to_str().ok())!=Some(format!("Bearer {SERVICE}").as_str()) {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        axum::Json(briareus_grafana_policy::Snapshot::from_policy(state.lock().await.clone())).into_response()
                    }
                }
            }).put({
                let state=grafana_state.clone();
                move |headers:axum::http::HeaderMap,axum::Json(p):axum::Json<briareus_grafana_policy::PolicyUpdate>| {
                    let state=state.clone();
                    async move {
                        use axum::response::IntoResponse;
                        if headers.get("authorization").and_then(|v|v.to_str().ok())!=Some(format!("Bearer {SERVICE}").as_str()) {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        let mut current=state.lock().await;
                        match p.apply(&current) {
                            Ok(p)=>{*current=p.clone();axum::Json(briareus_grafana_policy::Snapshot::from_policy(p)).into_response()},
                            Err(briareus_grafana_policy::UpdateError::Conflict)=>StatusCode::CONFLICT.into_response(),
                            Err(briareus_grafana_policy::UpdateError::Invalid)=>StatusCode::UNPROCESSABLE_ENTITY.into_response(),
                        }
                    }
                }
            }));
        let (grafana_origin, t5) = serve(grafana_router).await;
        let grafana_policy =
            crate::grafana_policy::GrafanaPolicyClient::at(&token, &grafana_origin).unwrap();
        let admin = AdminState::new(
            InternalState {
                accounts,
                policies,
                skills: crate::skills::SkillsClient::at(&token, &skills_origin).unwrap(),
                grafana_policy,
                token,
                events,
            },
            identity,
            directory,
            hands,
            files,
            snapshots,
            telemetry,
        );
        let (base, t3) = serve(runtime::app(admin.clone())).await;
        Self {
            root,
            db,
            admin,
            base,
            http: Client::builder().no_proxy().build().unwrap(),
            active,
            provider,
            skills_store,
            gateway_records: Arc::new(Mutex::new(Vec::new())),
            tasks: vec![t1, t2, t3, t4, t5],
        }
    }
    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{API}{path}", self.base))
            .bearer_auth(if path.starts_with("/skills/") {
                SKILL_PANEL_TOKEN
            } else {
                TOKEN
            })
            .header("Origin", ORIGIN)
    }
    async fn get(&self, path: &str) -> Value {
        let r = self.req(reqwest::Method::GET, path).send().await.unwrap();
        let status = r.status();
        let body = r.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    }
    async fn mutate(
        &self,
        method: reqwest::Method,
        path: &str,
        payload: Value,
        status: StatusCode,
    ) -> Value {
        let r = self.req(method, path).json(&payload).send().await.unwrap();
        let actual = r.status();
        let body = r.text().await.unwrap();
        assert_eq!(actual, status, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    }
    async fn ws(
        &self,
        token: &str,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let mut req = format!(
            "{}/admin/api/realtime",
            self.base.replace("http://", "ws://")
        )
        .into_client_request()
        .unwrap();
        req.headers_mut().insert("origin", ORIGIN.parse().unwrap());
        req.headers_mut().insert(
            "sec-websocket-protocol",
            format!("briareus.v1, bearer.{token}").parse().unwrap(),
        );
        let (ws, r) = connect_async(req).await.unwrap();
        assert_eq!(r.headers()["sec-websocket-protocol"], "briareus.v1");
        ws
    }

    // The Gateways' authorized node-wide projection is synthetic here; the
    // API must never store these events in the retired Panel audit table.
    async fn publish_gateway_call(&self, tool: &str) {
        let mut records = self.gateway_records.lock().await;
        let id = (records.len() + 1) as u64;
        records.push(json!({"id":id,"service":"fixture","tool":tool,"phase":"finished","mcp_outcome":"succeeded","http_status":200,"occurred_at_ms":1000,"duration_ms":0.1}));
        let value = json!({"version":1,"records":records.clone(),"total_calls":id,"limit":100,"scan_limited":false,"has_more":false,"next_before":null});
        drop(records);
        self.admin.publish("gateway.calls", "snapshot", value).await;
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
async fn read_ws(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    let m = tokio::time::timeout(Duration::from_secs(8), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(m.to_text().unwrap()).unwrap()
}

async fn retired_calls_routes_are_unavailable(f: &Fixture) {
    for (method, path) in [
        (reqwest::Method::GET, "/calls"),
        (reqwest::Method::GET, "/calls?limit=2"),
        (reqwest::Method::GET, "/calls/stream"),
        (reqwest::Method::GET, "/calls/obsolete"),
        (reqwest::Method::DELETE, "/calls"),
        (reqwest::Method::DELETE, "/calls/obsolete"),
        (reqwest::Method::POST, "/settings/cleanup-logs"),
    ] {
        let response = f.req(method, path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}
#[tokio::test]
async fn retired_panel_audit_topic_is_rejected() {
    let f = Fixture::start().await;
    let mut ws = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut ws).await["type"], "ready");
    ws.send(Message::Text(
        json!({"type":"subscribe","topics":["mcp.calls"]})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    assert_eq!(read_ws(&mut ws).await["code"], "invalid_topic");
}

#[tokio::test]
async fn realtime_lag_requires_reconnect_and_authoritative_snapshot() {
    let f = Fixture::start_with_gateway().await;
    let mut ws = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut ws).await["type"], "ready");
    f.prime_gateway().await;
    let subscribe = json!({"type":"subscribe","topics":["gateway.calls"]}).to_string();
    ws.send(Message::Text(subscribe.clone().into()))
        .await
        .unwrap();
    assert_eq!(read_ws(&mut ws).await["type"], "subscribed");
    assert_eq!(read_ws(&mut ws).await["type"], "snapshot");

    // Replay requires an authorized node-wide Gateway snapshot, not Panel history.
    f.publish_gateway_call("lag_recovery").await;
    assert_eq!(read_ws(&mut ws).await["type"], "snapshot");
    f.admin.core.events.fixture_burst();
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(message, Message::Close(Some(frame)) if u16::from(frame.code)==1013));

    let mut recovered = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut recovered).await["type"], "ready");
    recovered
        .send(Message::Text(subscribe.into()))
        .await
        .unwrap();
    assert_eq!(read_ws(&mut recovered).await["type"], "subscribed");
    let snapshot = read_ws(&mut recovered).await;
    assert_eq!(snapshot["type"], "snapshot");
    assert!(
        snapshot["data"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["tool"] == "lag_recovery")
    );
    f.db.close().await;
}

#[tokio::test]
async fn frontend_telemetry_requires_authorized_principal_and_origin() {
    let f = Fixture::start().await;
    let url = format!("{}{API}/telemetry", f.base);
    let batch = json!({"events":[{"id":"fixture","name":"app.start","level":"info",
        "occurredAt":"2026-01-01T00:00:00Z","route":"dashboard"}]});
    for (token, origin, status) in [
        (None, Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (Some("invalid"), Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (Some("denied"), Some(ORIGIN), StatusCode::FORBIDDEN),
        (Some(SERVICE), Some(ORIGIN), StatusCode::UNAUTHORIZED),
        (Some(TOKEN), None, StatusCode::FORBIDDEN),
        (
            Some(TOKEN),
            Some("https://foreign.fixture.test"),
            StatusCode::FORBIDDEN,
        ),
        (Some(TOKEN), Some(ORIGIN), StatusCode::OK),
    ] {
        let mut req = f.http.post(&url).json(&batch);
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        if let Some(origin) = origin {
            req = req.header("Origin", origin);
        }
        let response = req.send().await.unwrap();
        assert_eq!(response.status(), status);
        if status == StatusCode::OK {
            assert_eq!(response.json::<Value>().await.unwrap()["accepted"], 1);
        }
    }
    f.db.close().await;
}

#[tokio::test]
async fn account_verification_preserves_provider_evidence_and_panel_identity() {
    let mut f = Fixture::start().await;
    let (origin, task) = serve(Router::new()
        .route("/api/v4/user",get(|headers: HeaderMap| async move {
            match headers.get("private-token").and_then(|h| h.to_str().ok()) {
                Some("expired-fixture-token") => (StatusCode::UNAUTHORIZED,Json(json!({"error":"invalid_token","error_description":"Token is expired. You can either do re-authorization or token refresh.","detail":"fixture-body-marker"}))),
                Some("revoked-fixture-token") => (StatusCode::UNAUTHORIZED,Json(json!({"error":"revoked_token"}))),
                Some("denied-fixture-token") => (StatusCode::FORBIDDEN,Json(json!({"message":"fixture-body-marker"}))),
                Some("valid-fixture-token") => (StatusCode::OK,Json(json!({"id":42,"username":"fixture","name":"Fixture","email":"fixture@example.test"}))),
                _ => (StatusCode::UNAUTHORIZED,Json(json!({"message":"401 Unauthorized"}))),
            }
        }))).await;
    f.tasks.push(task);
    let mut payload = json!({"provider":"gitlab","auth_type":"private_token","alias":"verification-fixture","base_url":origin,"credential":"unknown-fixture-token"});
    let account = f
        .mutate(
            reqwest::Method::POST,
            "/accounts",
            payload.clone(),
            StatusCode::CREATED,
        )
        .await;
    let path = format!(
        "/accounts/gitlab/{}/verify",
        account["id"].as_str().unwrap()
    );
    let error = f
        .mutate(
            reqwest::Method::POST,
            &path,
            json!({}),
            StatusCode::BAD_GATEWAY,
        )
        .await;
    assert_eq!(error["error"]["code"], "provider_token_rejected");
    assert_eq!(error["error"]["provider_status"], 401);
    assert_eq!(error["error"]["status"], 502);
    payload["account_id"] = account["id"].clone();
    payload["draft_revision"] = json!("fixture:1");
    for (token, code, status) in [
        ("expired-fixture-token", "provider_token_expired", 401),
        ("revoked-fixture-token", "provider_token_revoked", 401),
        ("denied-fixture-token", "provider_permission_denied", 403),
    ] {
        payload["credential"] = json!(token);
        let error = f
            .mutate(
                reqwest::Method::POST,
                "/accounts/verify-candidate",
                payload.clone(),
                StatusCode::BAD_GATEWAY,
            )
            .await;
        assert_eq!(error["error"]["code"], code);
        assert_eq!(error["error"]["provider_status"], status);
        assert!(!error.to_string().contains(token));
        assert!(!error.to_string().contains("fixture-body-marker"));
    }
    payload["credential"] = json!("valid-fixture-token");
    let result = f
        .mutate(
            reqwest::Method::POST,
            "/accounts/verify-candidate",
            payload,
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        result["default_commit_identity"],
        json!({"name":"Fixture","email":"fixture@example.test"})
    );
    assert_eq!(f.get("/identity").await["authenticated"], true);
    let again = f
        .mutate(
            reqwest::Method::POST,
            &path,
            json!({}),
            StatusCode::BAD_GATEWAY,
        )
        .await;
    assert_eq!(again["error"]["code"], "provider_token_rejected");
    assert_eq!(f.get("/accounts").await["count"], 1);
    f.db.close().await;
}

#[tokio::test]
async fn admin_signoz_policy_is_account_scoped_and_revision_checked() {
    let f = Fixture::start().await;
    let a = f
        .admin
        .core
        .accounts
        .create(
            serde_json::from_value(json!({
                "alias":"signoz-fixture","provider":"signoz","auth_type":"signoz_api_key",
                "base_url":"https://signoz.example.test","credential":"synthetic-fixture-key"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let policy = f.get("/settings/signoz").await;
    assert_eq!(policy["grants"], json!([]));
    let grant = json!({"account_id":a.id,"account_revision":a.updated_at,"test_notifications_enabled":false});
    let enabled = json!({"grants":[grant],"revision":policy["revision"]});
    let saved = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/signoz",
            enabled.clone(),
            StatusCode::OK,
        )
        .await;
    assert_eq!(saved["grants"][0]["account_id"], a.id);
    assert_eq!(saved["grants"][0]["test_notifications_enabled"], false);
    f.mutate(
        reqwest::Method::PUT,
        "/settings/signoz",
        enabled,
        StatusCode::CONFLICT,
    )
    .await;
    let stale = json!({"grants":[{"account_id":a.id,"account_revision":"obsolete","test_notifications_enabled":true}],"revision":saved["revision"]});
    f.mutate(
        reqwest::Method::PUT,
        "/settings/signoz",
        stale,
        StatusCode::CONFLICT,
    )
    .await;
    let delivery = json!({"grants":[{"account_id":a.id,"account_revision":a.updated_at,"test_notifications_enabled":true}],"revision":saved["revision"]});
    let saved = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/signoz",
            delivery,
            StatusCode::OK,
        )
        .await;
    assert_eq!(saved["grants"][0]["test_notifications_enabled"], true);
    let revoked = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/signoz",
            json!({"grants":[],"revision":saved["revision"]}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(revoked["grants"], json!([]));
    assert_eq!(f.get("/settings/signoz").await, revoked);
}

async fn assert_retired_private_routes_absent(f: &Fixture) {
    for old in [
        "/internal/accounts/renamed/resolve?provider=github",
        "/internal/runtime-settings/github?include_commit_identity=true&account_id=renamed",
    ] {
        let response = f
            .http
            .get(format!("{}{old}", f.base))
            .bearer_auth(SERVICE)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{old}");
    }
}

async fn verify_grafana_write_policy(f: &Fixture) {
    let put = reqwest::Method::PUT;
    let interactive = f.mutate(put.clone(), "/settings/grafana",
        json!({"enabled_categories":["Alerting","Connection","Dashboard","Datasources","Navigation","Prometheus","RunPanelQuery","Search"],
            "writes_enabled":false,"ask_for_write_permission":true,"disabled_tools":[],"revision":3}),
        StatusCode::OK).await;
    assert_eq!(interactive["ask_for_write_permission"], true);
    assert_eq!(interactive["published_tools"].as_array().unwrap().len(), 31);
    assert_eq!(interactive["effective_tools"].as_array().unwrap().len(), 24);
    let auto = f.mutate(put.clone(), "/settings/grafana",
        json!({"enabled_categories":["Alerting","Connection","Dashboard","Datasources","Navigation","Prometheus","RunPanelQuery","Search"],
            "writes_enabled":true,"ask_for_write_permission":false,"revision":4}),
        StatusCode::OK).await;
    assert_eq!(auto["ask_for_write_permission"], false);
    assert_eq!(auto["published_tools"], auto["effective_tools"]);
    let overrides = f.mutate(put.clone(), "/settings/grafana",
        json!({"enabled_categories":["Alerting","Connection","Dashboard","Datasources","Navigation","Prometheus","RunPanelQuery","Search"],
            "writes_enabled":false,"ask_for_write_permission":false,"revision":5,
            "write_permissions":{"grafana_update_dashboard":"ask","grafana_create_folder":"allow","grafana_alerting_rules_write":"deny"}}),
        StatusCode::OK).await;
    assert_eq!(overrides["published_tools"].as_array().unwrap().len(), 31);
    assert!(
        overrides["effective_tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "grafana_create_folder")
    );
    assert!(
        !overrides["effective_tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "grafana_update_dashboard")
    );
    assert_eq!(
        overrides["write_permissions"]["grafana_update_dashboard"],
        "ask"
    );
    let legacy = f.mutate(put.clone(), "/settings/grafana",
        json!({"enabled_categories":["Alerting","Connection","Dashboard","Datasources","Navigation","Prometheus","RunPanelQuery","Search"],
            "writes_enabled":false,"revision":6}), StatusCode::OK).await;
    assert_eq!(legacy["write_permissions"], overrides["write_permissions"]);
    f.mutate(put.clone(), "/settings/grafana",
        json!({"enabled_categories":["Alerting","Connection","Dashboard","Datasources","Navigation","Prometheus","RunPanelQuery","Search"],
            "writes_enabled":false,"revision":7,"write_permissions":{"grafana_query_prometheus":"allow"}}),
        StatusCode::UNPROCESSABLE_ENTITY).await;
}

async fn verify_grafana_admin_policy(f: &Fixture) {
    let put = reqwest::Method::PUT;
    let g = f.get("/settings/grafana").await;
    assert_eq!(g["available_tools"].as_array().unwrap().len(), 145);
    assert_eq!(g["effective_tools"].as_array().unwrap().len(), 24);
    let p = json!({"enabled_categories":["SQL"],"writes_enabled":false,"revision":g["revision"],
        "disabled_tools":["grafana_query_sql"]});
    assert_eq!(
        f.mutate(put.clone(), "/settings/grafana", p.clone(), StatusCode::OK)
            .await["revision"],
        2
    );
    f.mutate(put.clone(), "/settings/grafana", p, StatusCode::CONFLICT)
        .await;
    let updated = f
        .mutate(
            put.clone(),
            "/settings/grafana",
            json!({"enabled_categories":["SQL"],"writes_enabled":false,"revision":2}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(updated["disabled_tools"], json!(["grafana_query_sql"]));
    assert!(
        !updated["effective_tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == "grafana_query_sql")
    );
    f.mutate(put.clone(), "/settings/grafana",
        json!({"enabled_categories":["SQL"],"writes_enabled":false,"revision":3,"disabled_tools":["unknown"]}),
        StatusCode::UNPROCESSABLE_ENTITY).await;

    f.mutate(
        put.clone(),
        "/settings/grafana",
        json!({"enabled_categories":["unknown"],"writes_enabled":false,"revision":3}),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    verify_grafana_write_policy(f).await;
}

async fn verify_panel_identity(f: &Fixture) {
    assert_eq!(
        f.http
            .get(format!("{}{API}/dashboard", f.base))
            .header("cookie", "session=forged")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.http
            .get(format!("{}{API}/identity", f.base))
            .bearer_auth("denied")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.get("/identity").await,
        json!({"authenticated":true,"username":"Fixture User","subject":"fixture-sub"})
    );
    assert_eq!(f.get("/bootstrap").await["node"]["id"], "fixture-node");
}

async fn verify_panel_identity_and_accounts(f: &Fixture) {
    let (delete, post, put) = (
        reqwest::Method::DELETE,
        reqwest::Method::POST,
        reqwest::Method::PUT,
    );
    verify_panel_identity(f).await;
    let payload = json!({"provider":"github","auth_type":"github_token","alias":"Fixture","credential":"fixture-secret"});
    assert_eq!(
        f.http
            .post(format!("{}{API}/accounts", f.base))
            .bearer_auth(TOKEN)
            .json(&payload)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let account = f
        .mutate(
            post.clone(),
            "/accounts",
            payload.clone(),
            StatusCode::CREATED,
        )
        .await;
    let id = account["id"].as_str().unwrap();
    assert!(account.get("credential").is_none());
    assert_eq!(f.get("/accounts").await["count"], 1);
    let mut update = payload.clone();
    update["alias"] = json!("renamed");
    update["credential"] = json!("");
    let commit_identity = json!({"name":"Fixture User","email":"commit@example.test"});
    update["commit_identity"] = commit_identity.clone();
    update["expected_updated_at"] = account["updated_at"].clone();
    let path = format!("/accounts/github/{id}");
    let saved = f
        .mutate(put.clone(), &path, update.clone(), StatusCode::OK)
        .await;
    assert_eq!(saved["alias"], "renamed");
    assert_eq!(saved["commit_identity"], commit_identity);
    f.mutate(put.clone(), &path, update, StatusCode::CONFLICT)
        .await;
    // The local SQLite fixture can still inspect its account directly, but
    // retired Panel private HTTP account and policy readers must stay absent.
    let resolved = f
        .admin
        .core
        .accounts
        .resolve(crate::accounts::Provider::Github, "renamed")
        .await
        .unwrap();
    assert_eq!(resolved.credential.as_str(), "fixture-secret");
    assert_eq!(
        serde_json::to_value(resolved.account.commit_identity).unwrap(),
        commit_identity
    );
    assert_retired_private_routes_absent(f).await;
    f.mutate(delete.clone(), &path, json!({}), StatusCode::OK)
        .await;
    assert_eq!(f.get("/accounts").await["count"], 0);
}

async fn verify_general_admin_settings(f: &Fixture) {
    let put = reqwest::Method::PUT;
    let settings = f.get("/settings").await;
    assert_eq!(
        settings["github"]["commit_identity"],
        json!({"name":"","email":""})
    );
    assert_eq!(
        settings["gitlab"]["commit_identity"],
        json!({"name":"","email":""})
    );
    let configured = json!({"name":"Fixture Agent","email":"agent@example.test"});
    let payload = json!({"expected_revision":settings["revision"],"reverse_idle_timeout_seconds":300.0,"browser_external_enabled":true,"browser_external_mcp_url":"https://example.test/mcp","browser_extension_token":"fixture-browser-token","browser_auto_disconnect_enabled":true,"browser_idle_timeout_seconds":720,"browser_profile_dir_name":"Profile A","github_commit_identity":configured});
    let updated = f
        .mutate(put.clone(), "/settings", payload.clone(), StatusCode::OK)
        .await;
    assert_eq!(updated["browser"]["extension_token_configured"], true);
    assert_eq!(updated["github"]["commit_identity"], configured);
    assert_eq!(
        updated["gitlab"]["commit_identity"],
        settings["gitlab"]["commit_identity"]
    );
    f.mutate(put.clone(), "/settings", payload, StatusCode::CONFLICT)
        .await;
    let partial=f.mutate(put.clone(),"/settings",json!({"expected_revision":updated["revision"],"reverse_idle_timeout_seconds":300.0,"browser_external_enabled":false}),StatusCode::OK).await;
    assert_eq!(partial["browser"]["external_enabled"], false);
    assert_eq!(partial["browser"]["auto_disconnect_enabled"], true);
    assert_eq!(partial["browser"]["idle_timeout_seconds"], 720);
    assert_eq!(partial["browser"]["profile_dir_name"], "Profile A");
    assert_eq!(partial["github"]["commit_identity"], configured);
    f.mutate(put.clone(), "/settings", json!({"expected_revision":partial["revision"],"reverse_idle_timeout_seconds":300.0,"github_commit_identity":{"name":"Invalid","email":""}}), StatusCode::BAD_REQUEST).await;
    assert_eq!(f.get("/settings").await["revision"], partial["revision"]);
    let reset = f.mutate(put.clone(), "/settings", json!({"expected_revision":partial["revision"],"reverse_idle_timeout_seconds":300.0,"github_commit_identity":{"name":"","email":""}}), StatusCode::OK).await;
    assert_eq!(
        reset["github"]["commit_identity"],
        json!({"name":"","email":""})
    );
}

#[tokio::test]
async fn admin_accounts_settings_audit_and_identity() {
    let f = Fixture::start().await;
    verify_panel_identity_and_accounts(&f).await;
    verify_grafana_admin_policy(&f).await;
    verify_general_admin_settings(&f).await;
    retired_calls_routes_are_unavailable(&f).await;
    assert!(f.get("/dashboard").await.get("calls").is_none());
    let focused = f.get("/dashboard/workspace").await;
    assert!(focused.get("workspace").is_some());
    assert!(focused.get("workspace_meta").is_some());
    assert!(focused.get("accounts").is_none());
    assert!(focused.get("analysis").is_none());
    assert!(focused.get("calls").is_none());
    let telemetry=f.mutate(reqwest::Method::POST,"/telemetry",json!({"events":[{"id":"fixture","name":"event","level":"info","occurredAt":"2026-01-01T00:00:00Z","route":"/test","attributes":{"password":"secret"}}]}),StatusCode::OK).await;
    assert_eq!(telemetry["accepted"], 1);
    f.db.close().await;
}

#[tokio::test]
async fn admin_hand_calls_files_coverage_and_realtime() {
    let (delete, get, post, put) = (
        reqwest::Method::DELETE,
        reqwest::Method::GET,
        reqwest::Method::POST,
        reqwest::Method::PUT,
    );
    let f = Fixture::start_with_gateway().await;
    let v = f.get("/terminal").await;
    assert_eq!(v["status"]["uid"], 1000);
    let v = f.get("/terminal/jobs/fixture").await;
    assert_eq!(v["tail"]["cursor"], 3616);
    f.mutate(
        post.clone(),
        "/terminal/jobs/fixture/cancel",
        json!({}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        delete.clone(),
        "/terminal/jobs/fixture",
        json!({}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        post.clone(),
        "/terminal/jobs/cleanup?older_than_hours=168",
        json!({}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        delete.clone(),
        "/terminal/workspaces/fixture",
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        f.get("/analysis/projects/ghp_fixture").await["programs"][0]["name"],
        "fixture.elf"
    );
    f.mutate(
        post.clone(),
        "/analysis/projects",
        json!({"name":"Fixture"}),
        StatusCode::OK,
    )
    .await;
    for path in [
        "/analysis/projects/ghp_fixture/open",
        "/analysis/projects/ghp_fixture/release",
    ] {
        f.mutate(post.clone(), path, json!({}), StatusCode::OK)
            .await;
    }
    f.mutate(
        delete.clone(),
        "/analysis/projects/ghp_fixture",
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(f.get("/analysis/workers").await["count"], 1);
    assert_eq!(f.get("/analysis/workers/0").await["worker_index"], 0);
    assert_eq!(f.get("/analysis/workers/0/heap").await["max_heap_mb"], 4096);
    f.mutate(
        put.clone(),
        "/analysis/workers/0",
        json!({"enabled":false}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        put.clone(),
        "/analysis/workers/0/heap",
        json!({"max_heap_mb":4096}),
        StatusCode::OK,
    )
    .await;
    for path in ["hard-stop", "start", "clear-queue", "recover"] {
        f.mutate(
            post.clone(),
            &format!("/analysis/workers/0/{path}"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    }
    let coverage = f
        .get("/analysis/projects/ghp_fixture/coverage?program=fixture.elf")
        .await;
    assert_eq!(coverage["meta"]["status"], "pending");
    let due = f.admin.snapshots.coverage_due().await.unwrap();
    assert_eq!(due.len(), 1);
    let result = crate::snapshots::coverage(&f.admin.hands, &due[0].1)
        .await
        .unwrap();
    assert_eq!(result["sample_size"], 50);
    assert_eq!(result["total_functions"], 100);
    f.admin.snapshots.success(&due[0].0, result).await.unwrap();
    assert_eq!(
        f.get("/analysis/projects/ghp_fixture/coverage?program=fixture.elf")
            .await["coverage"]["evaluated_functions"],
        50
    );
    assert_eq!(f.get("/browser/state").await["running"], true);
    f.mutate(
        put.clone(),
        "/browser/theme",
        json!({"color_scheme":"dark"}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        put.clone(),
        "/browser/tabs/policy",
        json!({"max_tabs":2,"idle_close_enabled":true,"idle_timeout_seconds":300}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        put.clone(),
        "/browser/tabs/policy",
        json!({"max_tabs":0,"idle_close_enabled":true,"idle_timeout_seconds":300}),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    let viewport = f
        .mutate(
            put.clone(),
            "/browser/viewport",
            json!({"page_id":"fixture-page","width":800,"height":600}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(viewport["viewport_revision"], 1);
    let debug = f
        .mutate(
            post.clone(),
            "/browser/remote-debug",
            json!({"page_id":"fixture-page"}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(debug["protocol"], "briareus.v1");
    assert_eq!(
        debug["websocket_path"],
        "/api/browser/cdp/page/fixture-target"
    );
    for path in ["hard-stop", "restart"] {
        f.mutate(
            post.clone(),
            &format!("/browser/{path}"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    }
    for legacy in [
        "/browser/external/status",
        "/browser/external/connect",
        "/browser/external/disconnect",
        "/browser/external/reset",
    ] {
        assert_eq!(
            f.req(get.clone(), legacy).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
    let before = f.provider.calls.lock().await.len();
    f.active.lock().await.remove("playwright");
    assert_eq!(
        f.req(get.clone(), "/browser/state")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(before, f.provider.calls.lock().await.len());
    f.active.lock().await.insert("playwright".into());
    assert_eq!(f.get("/browser/state").await["running"], true);
    let upload = |content: &str| {
        format!(
            "--fixture\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.txt\"\r\nContent-Type: text/plain\r\n\r\n{content}\r\n--fixture\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\nproject\r\n--fixture--\r\n"
        )
    };
    let response = f
        .req(post.clone(), "/files/upload")
        .header("content-type", "multipart/form-data; boundary=fixture")
        .body(upload("test-content"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let listing = f.get("/files?path=project").await;
    assert_eq!(listing["listing"]["entries"][0]["name"], "fixture.txt");
    assert_eq!(
        f.req(get.clone(), "/files/download?path=project/fixture.txt")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "test-content"
    );
    let response = f
        .req(post.clone(), "/files/upload")
        .header("content-type", "multipart/form-data; boundary=fixture")
        .body(upload("must-not-overwrite"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/passwd", f.root.path().join("workspace/escape")).unwrap();
    assert_ne!(
        f.req(get.clone(), "/files/download?path=escape")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_ne!(
        f.req(get.clone(), "/files/download?path=../db.sqlite")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    f.mutate(
        delete.clone(),
        "/files?path=project/fixture.txt",
        json!({}),
        StatusCode::OK,
    )
    .await;
    let mut ws = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut ws).await["type"], "ready");
    f.prime_gateway().await;
    ws.send(Message::Text(
        json!({"type":"subscribe","topics":["gateway.calls"]})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    assert_eq!(read_ws(&mut ws).await["type"], "subscribed");
    assert_eq!(read_ws(&mut ws).await["type"], "snapshot");
    f.prime_gateway().await;
    assert_eq!(read_ws(&mut ws).await["type"], "snapshot");
    ws.send(Message::Text(
        json!({"type":"subscribe","topic":"invalid"})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    assert_eq!(read_ws(&mut ws).await["code"], "invalid_topic");
    ws.send(Message::Text(json!({"type":"ping"}).to_string().into()))
        .await
        .unwrap();
    assert_eq!(read_ws(&mut ws).await["type"], "pong");
    let mut short = f.ws("fixture-short").await;
    assert_eq!(read_ws(&mut short).await["type"], "ready");
    let close = tokio::time::timeout(Duration::from_secs(4), short.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(close,Message::Close(Some(frame)) if u16::from(frame.code)==4401));
    f.db.close().await;
}

/// Read/write the Server's authoritative owner policy through its protected
/// admin route, never through the Panel cache or legacy settings table.
async fn set_server_owner_exec_limit(origin: &str, seconds: u64) {
    let client = Client::builder().no_proxy().build().unwrap();
    let url = format!("{origin}/internal/server/terminal-policy");
    let current = client
        .get(&url)
        .header(reqwest::header::HOST, "server-mcp-hand:8000")
        .bearer_auth("fixture-token")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let policy: Value = current.json().await.unwrap();
    let revision = policy["revision"].as_i64().unwrap();
    let replaced = client
        .put(&url)
        .header(reqwest::header::HOST, "server-mcp-hand:8000")
        .bearer_auth("fixture-token")
        .json(&json!({
            "revision":revision,
            "policy":{
                "max_concurrent_processes":1,
                "max_exec_timeout_seconds":seconds,
                "max_job_runtime_seconds":30
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replaced.status(), StatusCode::OK);
    let next: Value = replaced.json().await.unwrap();
    assert_eq!(next["revision"].as_i64(), Some(revision + 1));
    assert_eq!(
        next["policy"]["max_exec_timeout_seconds"].as_u64(),
        Some(seconds)
    );
}

/// Exercised by Server's real isolated wire fixture. This test never accepts
/// production destinations or credentials.
#[tokio::test]
#[ignore = "requires the disposable native Server HTTP fixture"]
async fn server_panel_wire() {
    let origin = std::env::var("BRIAREUS_TEST_SERVER_FIXTURE_ORIGIN")
        .expect("isolated Server fixture required");
    let parsed = url::Url::parse(&origin).unwrap();
    assert_eq!(parsed.scheme(), "http");
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert!(
        parsed.port().is_some()
            && parsed.path() == "/"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none()
    );
    let probe: Value = Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{origin}/health/discovery"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe["environment"], "fixture");
    assert_eq!(probe["service"]["id"], "server");
    let f = Fixture::start_at(Some(&format!("{origin}/mcp"))).await;
    let hands = &f.admin.hands;
    set_server_owner_exec_limit(&origin, 6).await;

    let id = "panel-admin-contract";
    assert!(
        !f.get("/terminal").await["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["workspace_id"] == id)
    );
    hands
        .call("server", "workspace_create", json!({"workspace_id":id}))
        .await
        .unwrap();
    let exec = hands
        .call(
            "server",
            "terminal_exec",
            json!({"workspace_id":id,"command":"true","timeout_seconds":100}),
        )
        .await
        .unwrap();
    assert_eq!(
        exec["timeout_seconds"].as_f64(),
        Some(6.0),
        "Server must use the authoritative Server-owned PostgreSQL policy"
    );
    set_server_owner_exec_limit(&origin, 10).await;
    let overview = f.get("/terminal").await;
    assert!(
        overview["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["workspace_id"] == id)
    );
    let job=hands.call("server","job_start",json!({"workspace_id":id,"command":"printf panel-wire-ok; sleep 20","timeout_seconds":30})).await.unwrap();
    let job_id = job["job_id"].as_str().unwrap();
    let path = format!("/terminal/jobs/{job_id}");
    let mut output = false;
    for _ in 0..20 {
        let response = f.get(&path).await;
        assert_eq!(response["job"]["job_id"], job_id);
        if response["tail"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("panel-wire-ok")
        {
            output = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(output);
    let response = f
        .mutate(
            reqwest::Method::POST,
            &format!("{path}/cancel"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(response["state"], "cancelled");
    assert_eq!(
        f.mutate(reqwest::Method::DELETE, &path, json!({}), StatusCode::OK)
            .await["deleted"],
        true
    );
    assert_eq!(
        f.mutate(
            reqwest::Method::POST,
            "/terminal/jobs/cleanup?older_than_hours=168",
            json!({}),
            StatusCode::OK
        )
        .await["dry_run"],
        false
    );
    assert_eq!(
        f.mutate(
            reqwest::Method::DELETE,
            &format!("/terminal/workspaces/{id}"),
            json!({}),
            StatusCode::OK
        )
        .await["deleted"],
        true
    );
    assert!(
        !f.get("/terminal").await["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["workspace_id"] == id)
    );
    f.db.close().await;
}

mod fanout;

#[tokio::test]
async fn skills_admin_and_private_reader_boundary() {
    use briareus_skills_registry::{SourceSpec, import_files};
    use std::collections::BTreeMap;
    let f = Fixture::start().await;
    let create = json!({"id":"fixture","repository":"example/workflows","marketplace_root":""});
    let unauth = f
        .http
        .post(format!("{}{API}/skills/sources", f.base))
        .json(&create)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let created = f
        .mutate(
            reqwest::Method::POST,
            "/skills/sources",
            create,
            StatusCode::OK,
        )
        .await;
    assert_eq!(created["generation"], 0);
    let spec: SourceSpec = serde_json::from_value(created["source"].clone()).unwrap();
    let files:BTreeMap<_,_>=[
        (".agents/plugins/marketplace.json",r#"{"plugins":[{"name":"fixture","source":{"source":"local","path":"plugins/fixture"}}]}"#),
        ("plugins/fixture/plugin.json",r#"{"name":"fixture","version":"1","skills":"skills"}"#),
        ("plugins/fixture/skills/demo/SKILL.md","---\nname: demo\ndescription: Fixture skill\n---\nApproved instructions.\n"),
    ].into_iter().map(|(k,v)|(k.to_owned(),v.as_bytes().to_vec())).collect();
    let snapshot = import_files(spec, "b".repeat(40), files).unwrap();
    let digest = snapshot.digest().unwrap();
    f.skills_store
        .stage_snapshot("fixture", 0, snapshot)
        .await
        .unwrap();
    let private = format!("{}/internal/skills/sources", f.base);
    let r = f
        .http
        .get(&private)
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = f
        .http
        .get(&private)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap(), json!([]));
    let candidate = f
        .get(&format!("/skills/sources/fixture/review?revision={digest}"))
        .await;
    assert_eq!(candidate[0]["name"], "demo");
    f.mutate(
        reqwest::Method::POST,
        "/skills/sources/fixture/activate",
        json!({"generation":1,"revision":digest}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        reqwest::Method::PUT,
        "/skills/sources/fixture/settings",
        json!({"generation":2,"settings":{"enabled":true}}),
        StatusCode::OK,
    )
    .await;
    let r = f
        .http
        .get(&private)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()[0]["source"], "fixture");
    // The binary export remains a protected, explicit route; no public writer.
    let export_path = "/skills/sources/fixture/export";
    let mut export =
        json!({"generation":3,"revision":digest,"target":{"kind":"package","package":"fixture"}});
    let unauth = f
        .http
        .post(format!("{}{API}{export_path}", f.base))
        .json(&export)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let refused = f
        .req(reqwest::Method::POST, export_path)
        .json(&export)
        .send()
        .await
        .unwrap();
    assert!(refused.status().is_client_error());
    assert_ne!(
        refused
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    export["allow_private"] = json!(true);
    let downloaded = f
        .req(reqwest::Method::POST, export_path)
        .json(&export)
        .send()
        .await
        .unwrap();
    assert_eq!(downloaded.status(), StatusCode::OK);
    assert_eq!(downloaded.headers()["content-type"], "application/zip");
    assert_eq!(downloaded.headers()["cache-control"], "no-store");
    let archive = downloaded.bytes().await.unwrap();
    assert!(archive.starts_with(b"PK\x03\x04"));
    assert!(
        archive
            .windows(b"Approved instructions.".len())
            .any(|w| w == b"Approved instructions.")
    );
    assert!(
        archive
            .windows(b"plugin.json".len())
            .any(|w| w == b"plugin.json")
    );
    export["generation"] = json!(2);
    f.mutate(
        reqwest::Method::POST,
        export_path,
        export,
        StatusCode::CONFLICT,
    )
    .await;

    let url =
        format!("{private}/fixture/read?revision={digest}&package=fixture&name=demo&path=SKILL.md");
    let r = f.http.get(&url).bearer_auth(SERVICE).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(
        r.json::<Value>().await.unwrap()["data"]
            .as_str()
            .unwrap()
            .contains("Approved instructions.")
    );
    f.mutate(
        reqwest::Method::PUT,
        "/skills/sources/fixture/settings",
        json!({"generation":3,"settings":{"enabled":false}}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        f.http
            .get(url)
            .bearer_auth(SERVICE)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn skills_local_editor_http_contract() {
    let f = Fixture::start().await;
    let base = "/skills/sources/local-fixture";
    let created = f
        .mutate(
            reqwest::Method::POST,
            "/skills/sources",
            json!({"id":"local-fixture","kind":"local"}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(created["source"]["kind"], "local");
    let payload = json!({"generation":0,"parent":null,"edit":{
        "operation":"create_skill","package":"local","name":"demo",
        "description":"Local workflow","body":"Original instructions."
    }});
    let draft_path = format!("{base}/draft");
    let unauth = f
        .http
        .post(format!("{}{API}{draft_path}", f.base))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let first = f
        .mutate(
            reqwest::Method::POST,
            &draft_path,
            payload.clone(),
            StatusCode::OK,
        )
        .await;
    let digest = first["revisions"][0]["digest"].as_str().unwrap();
    assert_eq!(first["active"], Value::Null);
    assert_eq!(first["revisions"][0]["commit"], Value::Null);
    f.mutate(
        reqwest::Method::POST,
        &draft_path,
        payload,
        StatusCode::CONFLICT,
    )
    .await;
    f.mutate(
        reqwest::Method::POST,
        &format!("{base}/activate"),
        json!({"generation":1,"revision":digest}),
        StatusCode::OK,
    )
    .await;
    f.mutate(reqwest::Method::PUT,&format!("{base}/settings"),json!({"generation":2,"settings":{
        "enabled":true,"mandatory":[{"skill":{"package":"local","name":"demo"},"scope":{"kind":"all"},"priority":5}]
    }}),StatusCode::OK).await;
    let original = format!(
        "{}/internal/skills/sources/local-fixture/read?revision={digest}&package=local&name=demo&path=SKILL.md",
        f.base
    );
    let second = f
        .mutate(
            reqwest::Method::POST,
            &draft_path,
            json!({"generation":3,"parent":digest,"edit":{
                "operation":"put_text","skill":{"package":"local","name":"demo"},"path":"SKILL.md",
                "text":"---\nname: demo\ndescription: Revised workflow\n---\nRevised instructions."
            }}),
            StatusCode::OK,
        )
        .await;
    let new_digest = second["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["digest"] != digest)
        .unwrap()["digest"]
        .as_str()
        .unwrap();
    assert_eq!(second["active"], digest);
    let read = f
        .http
        .get(&original)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    assert!(
        read.json::<Value>().await.unwrap()["data"]
            .as_str()
            .unwrap()
            .contains("Original instructions.")
    );
    let review = f.get(&format!("{base}/review?revision={new_digest}")).await;
    assert_eq!(review[0]["description"], "Revised workflow");
    assert_eq!(review[0]["parent_revision"], digest);
    f.mutate(
        reqwest::Method::POST,
        &format!("{base}/activate"),
        json!({"generation":4,"revision":new_digest}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        f.http
            .get(&original)
            .bearer_auth(SERVICE)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let disabled=f.mutate(reqwest::Method::PUT,&format!("{base}/settings"),json!({"generation":5,"settings":{
        "enabled":true,"disabled_skills":["local/demo"],"mandatory":[{"skill":{"package":"local","name":"demo"},"scope":{"kind":"all"},"priority":5}]
    }}),StatusCode::OK).await;
    assert_eq!(
        disabled["settings"]["mandatory"].as_array().unwrap().len(),
        1
    );
    let url = format!("{}/internal/skills/sources/local-fixture/bootstrap", f.base);
    let bootstrap = f
        .http
        .get(&url)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(bootstrap["skills"], json!([]));
    assert_eq!(bootstrap["mandatory"], json!([]));
    f.mutate(reqwest::Method::PUT,&format!("{base}/settings"),json!({"generation":6,"settings":{
        "enabled":true,"mandatory":[{"skill":{"package":"local","name":"demo"},"scope":{"kind":"all"},"priority":5}]
    }}),StatusCode::OK).await;
    let bootstrap = f
        .http
        .get(&url)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(bootstrap["skills"][0]["revision"], new_digest);
    assert_eq!(bootstrap["mandatory"][0]["priority"], 5);
}

#[tokio::test]
async fn skills_grants_are_browser_only_and_operator_identity_is_not_caller_controlled() {
    use briareus_skills_contracts::*;
    let f = Fixture::start().await;
    let key = SkillsIdentityKey::new("fixture-token", "fixture-node").unwrap();
    let actor = key
        .verify(
            &key.issue("agent", "client", "Agent", unix_now().unwrap() + 600)
                .unwrap(),
        )
        .unwrap();
    f.skills_store.observe_client(&actor).await.unwrap();
    let before = f.skills_store.delegation_state().await.unwrap();
    let path = format!("/skills/permissions/{}", actor.client().id);
    let payload = GrantUpdate {
        generation: before.generation,
        grants: vec![SkillGrant {
            permission: SkillPermission::Edit,
            scope: GrantScope::source("fixture"),
        }],
        updates_enabled: None,
        forget: false,
    };
    for (method, suffix) in [
        (reqwest::Method::GET, "/skills/permissions"),
        (reqwest::Method::GET, "/skills/sources"),
        (reqwest::Method::POST, "/skills/sources/fixture/sync"),
        (reqwest::Method::PUT, path.as_str()),
    ] {
        let response = f
            .http
            .request(method, format!("{}{API}{suffix}", f.base))
            .bearer_auth(TOKEN)
            .header("Origin", ORIGIN)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(f.skills_store.delegation_state().await.unwrap(), before);
    // The operator endpoint must forward the verified session principal.
    // The fixture has no enabled approved GitHub source, so no sync occurs.
    let browser_sync = f
        .req(reqwest::Method::POST, "/skills/sources/fixture/sync")
        .header(SKILLS_OPERATOR_HEADER, principal_key("forged", "operator"))
        .json(&serde_json::json!({"generation":0}))
        .send()
        .await
        .unwrap();
    assert_eq!(browser_sync.status(), StatusCode::NOT_FOUND);
    let response = f
        .req(reqwest::Method::PUT, &path)
        .header(SKILLS_OPERATOR_HEADER, principal_key("forged", "operator"))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        response.text().await.unwrap()
    );
    let after = f.skills_store.delegation_state().await.unwrap();
    assert_eq!(after.clients[0].grants, payload.grants);
    assert_eq!(
        after.events.last().unwrap().actor,
        principal_key("fixture-sub", "fixture")
    );
    assert_eq!(
        f.get("/skills/permissions").await["generation"],
        after.generation
    );
}

#[tokio::test]
async fn appium_registry_admin_denies_external_mcp_bearers_before_private_provider_access() {
    let fixture = Fixture::start().await;
    for (method, path) in [
        (reqwest::Method::GET, "/appium/profiles"),
        (reqwest::Method::PUT, "/appium/profiles"),
        (
            reqwest::Method::GET,
            "/appium/profiles/check?profile_id=android-test",
        ),
    ] {
        let response = fixture
            .http
            .request(method, format!("{}{API}{path}", fixture.base))
            .bearer_auth(TOKEN)
            .header("Origin", ORIGIN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
}
