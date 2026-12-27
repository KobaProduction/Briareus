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

use crate::schema_fixture;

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
    analysis_mode: Arc<Mutex<String>>,
}
impl ProviderFixture {
    async fn project_policy(&self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "project_session_settings" => Some(json!({
                "idle_timeout_seconds":*self.idle.lock().await,
                "auto_release_enabled":true,"source":"fixture",
            })),
            "set_project_idle_timeout" => {
                *self.idle.lock().await = args["idle_timeout_seconds"].as_f64().unwrap();
                Some(json!({"idle_timeout_seconds":*self.idle.lock().await,
                    "auto_release_enabled":true,"source":"fixture"}))
            }
            _ => None,
        }
    }

    fn analysis_projects(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "list_projects" => json!({"projects":[{
                "project_id":"ghp_fixture","name":"Fixture","path":"/projects/team/Fixture",
                "session":"active"}],"workers":[{"worker_index":0,"project_id":"ghp_fixture",
                "running":true}]}),
            "project_session_info" => json!({"session":"active","project_id":args["project_id"]}),
            "list_project_files" => json!({"files":[]}),
            "list_active_programs" => json!({"programs":[{"name":"fixture.elf"}]}),
            "create_project" => json!({"project_id":"ghp_created","name":args["name"]}),
            "open_project" | "release_project_session" | "delete_project" => {
                json!({"project_id":args["project_id"],"ok":true})
            }
            _ => return None,
        })
    }

    fn analysis_workers(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "job_list" if args["compact"] == true => {
                json!({"jobs":[],"count":0,"journal_healthy":true,"project_id":args["project_id"]})
            }
            "job_cancel" if args["operation"] == "job_cancel" => {
                json!({"cancel_requested":true,"state":"accepted"})
            }
            "worker_heap_settings" | "set_worker_max_heap_mb" => {
                json!({"worker_index":args["worker_index"],"max_heap_mb":4096})
            }
            "set_worker_enabled" | "hard_stop_worker" | "start_worker" | "clear_worker_queue"
            | "recover_worker" => json!({"worker_index":args["worker_index"],"ok":true}),
            _ => return None,
        })
    }

    fn analysis_coverage(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "query_actions" | "query_functions" => {
                let standard = name == "query_functions";
                match args["kind"].as_str()? {
                    "count" => Self::analysis_coverage_count(standard),
                    "list" => Self::analysis_coverage_listing(standard, args),
                    _ => return None,
                }
            }
            "measure_action_documentation" | "analyze_function_completeness" => {
                json!({"results":args["addresses"].as_str()?.split(',').map(|_|json!({
                    "effective_score":80,"completeness_score":50,"has_custom_name":true
                })).collect::<Vec<_>>()})
            }
            _ => return None,
        })
    }

    fn analysis_coverage_listing(standard: bool, args: &Value) -> Value {
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"].as_u64().unwrap_or(100) as usize;
        let values: Vec<_> = (offset..100.min(offset.saturating_add(limit)))
            .map(|index| json!({"address":format!("{index:04x}")}))
            .collect();
        if standard {
            json!({"functions":values})
        } else {
            json!({"actions":values})
        }
    }

    fn analysis_coverage_count(standard: bool) -> Value {
        if standard {
            json!({"function_count":100})
        } else {
            json!({"action_count":100})
        }
    }

    fn server_status(name: &str) -> Option<Value> {
        Some(match name {
            "terminal_status" => json!({"resources":{"available":true,"cpu_cores":2.0,
                "memory_bytes":1024,"pids_limit":100,"pids_current":10,"zombie_processes":0},
                "uid":1000,"gid":1000,"groups":[],"home":"/home/agent","workspace_root":"/workspace",
                "shell":"/bin/sh","workspaces":1,"jobs":{},"disk":{"total_bytes":10000,
                "used_bytes":2000,"free_bytes":8000},"tools":{},"serial_devices":[],
                "ssh_public_keys":[],"git_configured":false}),
            "workspace_list" => json!({"workspaces":[{"workspace_id":"fixture",
                "path":"projects/fixture","modified_at":"2026-01-01T00:00:00Z",
                "active_jobs":0}],"count":1}),
            "job_list" => json!({"jobs":[fixture_job("fixture")],"count":1,
                "total":1,"offset":0,"limit":100,"truncated":false}),
            _ => return None,
        })
    }

    fn server_jobs(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "job_status" | "job_cancel" => {
                fixture_job(args["job_id"].as_str().unwrap_or("fixture"))
            }
            "job_read" => json!({"job_id":args["job_id"],"cursor":args["cursor"],
                "next_cursor":20000,"output":"fixture output","total_output_bytes":20000,
                "state":"completed","eof":true,"output_truncated":false}),
            "job_delete" => json!({"job_id":args["job_id"],"deleted":true,
                "reason":"","freed_bytes":1}),
            "job_cleanup" => json!({"dry_run":false,"older_than_hours":args["older_than_hours"],
                "job_ids":[],"count":0,"candidate_bytes":0,"freed_bytes":0,"reason":""}),
            "workspace_delete" => json!({"workspace_id":args["workspace_id"],"deleted":true,
                "reason":"","freed_bytes":1}),
            _ => return None,
        })
    }

    fn browser_tool(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "browser_status" => json!({"running":true,"pages":[{"page_id":"fixture-page"}]}),
            "browser_set_theme" => json!({"running":true,"color_scheme":args["color_scheme"]}),
            "browser_set_tab_policy" => json!({"running":true,"tab_policy":args}),
            "browser_set_viewport" => json!({"page_id":args["page_id"],
                "viewport":{"width":args["width"],"height":args["height"]},
                "requested_viewport":{"width":args["width"],"height":args["height"]},
                "viewport_revision":1}),
            "browser_debug_target" => json!({"page_id":args["page_id"],
                "target_id":"fixture-target","title":"Fixture","url":"https://example.test/"}),
            "browser_hard_stop" => json!({"stopped":true,"profile_preserved":true}),
            "browser_restart" => json!({"running":true}),
            _ => return None,
        })
    }

    async fn tool_result(&self, name: &str, args: &Value) -> Option<Value> {
        if name == "diagnostics" && args["topic"] == "mode" {
            let mode = self.analysis_mode.lock().await.clone();
            return Some(json!({"mode":if mode=="standard"{"standard"}else{"command"}}));
        }
        if let Some(value) = self.project_policy(name, args).await {
            return Some(value);
        }
        Self::analysis_projects(name, args)
            .or_else(|| Self::analysis_workers(name, args))
            .or_else(|| Self::analysis_coverage(name, args))
            .or_else(|| Self::server_status(name))
            .or_else(|| Self::server_jobs(name, args))
            .or_else(|| Self::browser_tool(name, args))
    }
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
        let native = fixture_operation(&name, &args)?;
        let result = self
            .tool_result(native, &args)
            .await
            .ok_or_else(|| ErrorData::invalid_params("unexpected fixture call", None))?;
        Ok(CallToolResponse::Complete(CallToolResult::structured(
            result,
        )))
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

type MockGrafanaPolicy = Arc<Mutex<briareus_grafana_policy::Policy>>;

fn service_fixture_authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        == Some(format!("Bearer {SERVICE}").as_str())
}

async fn grafana_fixture_get(
    axum::extract::State(state): axum::extract::State<MockGrafanaPolicy>,
    headers: HeaderMap,
) -> Response {
    if !service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(briareus_grafana_policy::Snapshot::from_policy(
        state.lock().await.clone(),
    ))
    .into_response()
}

async fn grafana_fixture_put(
    axum::extract::State(state): axum::extract::State<MockGrafanaPolicy>,
    headers: HeaderMap,
    Json(update): Json<briareus_grafana_policy::PolicyUpdate>,
) -> Response {
    if !service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut current = state.lock().await;
    match update.apply(&current) {
        Ok(next) => {
            *current = next.clone();
            Json(briareus_grafana_policy::Snapshot::from_policy(next)).into_response()
        }
        Err(briareus_grafana_policy::UpdateError::Conflict) => StatusCode::CONFLICT.into_response(),
        Err(briareus_grafana_policy::UpdateError::Invalid) => {
            StatusCode::UNPROCESSABLE_ENTITY.into_response()
        }
    }
}

async fn start_grafana_fixture(
    token: &ServiceToken,
) -> (
    crate::grafana_policy::GrafanaPolicyClient,
    tokio::task::JoinHandle<()>,
) {
    // The real Grafana storage and HTTP route are tested by its Hand owner.
    let state: MockGrafanaPolicy =
        Arc::new(Mutex::new(briareus_grafana_policy::Policy::core_read_only()));
    let router = Router::new()
        .route(
            briareus_grafana_policy::MANAGEMENT_PATH,
            get(grafana_fixture_get).put(grafana_fixture_put),
        )
        .with_state(state);
    let (origin, task) = serve(router).await;
    let client = crate::grafana_policy::GrafanaPolicyClient::at(token, &origin).unwrap();
    (client, task)
}

async fn start_identity_fixture() -> (GatewayIdentity, ServiceToken, tokio::task::JoinHandle<()>) {
    let router = Router::new()
        .route("/internal/identity/v1/metadata", get(metadata))
        .route("/internal/identity/v1/verify", post(verify));
    let (origin, task) = serve(router).await;
    let token = ServiceToken::new(SERVICE).unwrap();
    let identity = GatewayIdentity::connect_at(&token, &origin).await.unwrap();
    (identity, token, task)
}

struct McpFixture {
    provider: ProviderFixture,
    active: Arc<Mutex<BTreeSet<String>>>,
    directory: Directory,
    hands: Hands,
    task: tokio::task::JoinHandle<()>,
}

async fn serve_fixture_provider(
    provider: ProviderFixture,
) -> (String, tokio::task::JoinHandle<()>) {
    serve(private_mcp_router(
        provider,
        ServiceIdentity::new("fixture", "Fixture", "svc").unwrap(),
        "fixture".into(),
        PrivateMcpSettings::from_csv(None, None),
    ))
    .await
}

fn fixture_directory() -> (Arc<Mutex<BTreeSet<String>>>, Directory) {
    let active = Arc::new(Mutex::new(BTreeSet::from([
        "server".into(),
        "ghidra".into(),
        "playwright".into(),
    ])));
    (active.clone(), Directory::fixture(active))
}

impl McpFixture {
    async fn start(server: Option<&str>) -> Self {
        let provider = ProviderFixture::default();
        *provider.idle.lock().await = 300.0;
        let (origin, task) = serve_fixture_provider(provider.clone()).await;
        let (active, directory) = fixture_directory();
        let mock = format!("{origin}/mcp");
        let hands = Hands::fixture(directory.clone(), server.unwrap_or(&mock));
        Self {
            provider,
            active,
            directory,
            hands,
            task,
        }
    }
}

async fn start_skills_fixture(
    root: &std::path::Path,
    token: &ServiceToken,
) -> (
    crate::skills::SkillsClient,
    briareus_skills_registry::SkillStore,
    tokio::task::JoinHandle<()>,
) {
    let db = briareus_skills_registry::database::Database::connect(
        briareus_skills_registry::database::DatabaseSettings::Sqlite(root.join("skills.sqlite")),
    )
    .await
    .unwrap();
    db.initialize_empty().await.unwrap();
    let store = briareus_skills_registry::SkillStore::new(db);
    let router = briareus_skills_registry::routes::router(store.clone(), SERVICE).unwrap();
    let (origin, task) = serve(router).await;
    let client = crate::skills::SkillsClient::at(token, &origin).unwrap();
    (client, store, task)
}

fn fixture_telemetry() -> Telemetry {
    Telemetry::new(&briareus_telemetry::TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-control-panel-api".into(),
        scope: "control-panel-api".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

struct FixtureSources {
    identity: GatewayIdentity,
    token: ServiceToken,
    mcp: McpFixture,
    skills: crate::skills::SkillsClient,
    skills_store: briareus_skills_registry::SkillStore,
    grafana_policy: crate::grafana_policy::GrafanaPolicyClient,
    tasks: [tokio::task::JoinHandle<()>; 3],
}

impl FixtureSources {
    async fn start(root: &std::path::Path, server: Option<&str>) -> Self {
        let (identity, token, identity_task) = start_identity_fixture().await;
        let mcp = McpFixture::start(server).await;
        let (skills, skills_store, skills_task) = start_skills_fixture(root, &token).await;
        let (grafana_policy, grafana_task) = start_grafana_fixture(&token).await;
        Self {
            identity,
            token,
            mcp,
            skills,
            skills_store,
            grafana_policy,
            tasks: [identity_task, skills_task, grafana_task],
        }
    }

    fn core(&self, db: &Database) -> InternalState {
        let cipher = CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap();
        InternalState {
            accounts: Accounts::new(db.clone(), cipher.clone()),
            policies: Policies::new(db.clone(), cipher),
            skills: self.skills.clone(),
            grafana_policy: self.grafana_policy.clone(),
            token: self.token.clone(),
            events: Events::local(),
        }
    }

    fn dependencies(
        &self,
        db: &Database,
        root: &std::path::Path,
    ) -> crate::admin::AdminDependencies {
        crate::admin::AdminDependencies {
            identity: self.identity.clone(),
            directory: self.mcp.directory.clone(),
            hands: self.mcp.hands.clone(),
            files: Files::new(root.join("workspace"), 1024 * 1024).unwrap(),
            snapshots: Snapshots::new(db.clone()),
            telemetry: fixture_telemetry(),
        }
    }

    fn admin_state(&self, db: &Database, root: &std::path::Path) -> AdminState {
        AdminState::new(self.core(db), self.dependencies(db, root))
    }
}

struct FixtureBootstrap {
    root: tempfile::TempDir,
    db: Database,
    sources: FixtureSources,
    admin: AdminState,
    base: String,
    api_task: tokio::task::JoinHandle<()>,
}

impl FixtureBootstrap {
    fn owner_parts(
        sources: FixtureSources,
        api_task: tokio::task::JoinHandle<()>,
    ) -> (
        McpFixture,
        briareus_skills_registry::SkillStore,
        Vec<tokio::task::JoinHandle<()>>,
    ) {
        let FixtureSources {
            mcp,
            skills_store,
            tasks,
            ..
        } = sources;
        let [identity_task, skills_task, grafana_task] = tasks;
        let mut tasks = vec![identity_task];
        // Preserve the five independent fixtures' teardown ownership.
        tasks.push(api_task);
        tasks.push(skills_task);
        tasks.push(grafana_task);
        (mcp, skills_store, tasks)
    }

    fn finish(self) -> Fixture {
        let (mcp, skills_store, mut tasks) = Self::owner_parts(self.sources, self.api_task);
        tasks.insert(1, mcp.task);
        Fixture {
            root: self.root,
            db: self.db,
            admin: self.admin,
            base: self.base,
            http: Client::builder().no_proxy().build().unwrap(),
            active: mcp.active,
            provider: mcp.provider,
            skills_store,
            gateway_records: Arc::new(Mutex::new(Vec::new())),
            tasks,
        }
    }
}

async fn fixture_database(root: &std::path::Path) -> Database {
    let db = Database::connect(DatabaseSettings::Sqlite(root.join("db.sqlite")))
        .await
        .unwrap();
    migrate_fixture_schema(&db).await;
    db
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
        let db = fixture_database(root.path()).await;
        let sources = FixtureSources::start(root.path(), server).await;
        let admin = sources.admin_state(&db, root.path());
        let (base, api_task) = serve(runtime::app(admin.clone())).await;
        FixtureBootstrap {
            root,
            db,
            sources,
            admin,
            base,
            api_task,
        }
        .finish()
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
async fn guidance_requires_panel_session_and_rejects_developer_edits() {
    let f = Fixture::start().await;
    let path = "/guidance/analysis-g";
    let update = json!({"entries":[]});
    for method in [reqwest::Method::GET, reqwest::Method::PUT] {
        let response = f.req(method, path).json(&update).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    reject_developer_guidance_edits(&f, path, &update).await;
}

async fn reject_developer_guidance_edits(f: &Fixture, path: &str, update: &Value) {
    let url = format!("{}{API}{path}", f.base);
    for field in ["developer", "subject", "owner_key", "guide", "instructions"] {
        let mut bad = update.clone();
        bad[field] = json!("overwrite");
        let response = f
            .http
            .put(&url)
            .bearer_auth(SKILL_PANEL_TOKEN)
            .header("Origin", ORIGIN)
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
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

type FixtureSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn subscribe_gateway_calls(ws: &mut FixtureSocket, subscription: &str) {
    ws.send(Message::Text(subscription.to_owned().into()))
        .await
        .unwrap();
    assert_eq!(read_ws(ws).await["type"], "subscribed");
}

async fn assert_gateway_realtime_ready(f: &Fixture, ws: &mut FixtureSocket, subscription: &str) {
    assert_eq!(read_ws(ws).await["type"], "ready");
    f.prime_gateway().await;
    subscribe_gateway_calls(ws, subscription).await;
    assert_eq!(read_ws(ws).await["type"], "snapshot");
}

async fn assert_lagged_gateway_receiver(f: &Fixture, ws: &mut FixtureSocket) {
    // Lagged delivery cannot be mistaken for an authoritative complete journal.
    f.publish_gateway_call("lag_recovery").await;
    assert_eq!(read_ws(ws).await["type"], "snapshot");
    f.admin.core.events.fixture_burst();
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(message, Message::Close(Some(frame)) if u16::from(frame.code)==1013));
}

async fn assert_authoritative_reconnect(f: &Fixture, subscription: &str) {
    let mut recovered = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut recovered).await["type"], "ready");
    subscribe_gateway_calls(&mut recovered, subscription).await;
    let snapshot = read_ws(&mut recovered).await;
    assert_eq!(snapshot["type"], "snapshot");
    assert!(
        snapshot["data"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["tool"] == "lag_recovery")
    );
}

#[tokio::test]
async fn realtime_lag_requires_reconnect_and_authoritative_snapshot() {
    let f = Fixture::start_with_gateway().await;
    let mut ws = f.ws(TOKEN).await;
    let subscription = json!({"type":"subscribe","topics":["gateway.calls"]}).to_string();
    assert_gateway_realtime_ready(&f, &mut ws, &subscription).await;
    assert_lagged_gateway_receiver(&f, &mut ws).await;
    assert_authoritative_reconnect(&f, &subscription).await;
    f.db.close().await;
}

#[derive(Clone, Copy)]
struct TelemetryProbe {
    token: Option<&'static str>,
    origin: Option<&'static str>,
    status: StatusCode,
}

const TELEMETRY_PROBES: &[TelemetryProbe] = &[
    TelemetryProbe {
        token: None,
        origin: Some(ORIGIN),
        status: StatusCode::UNAUTHORIZED,
    },
    TelemetryProbe {
        token: Some("invalid"),
        origin: Some(ORIGIN),
        status: StatusCode::UNAUTHORIZED,
    },
    TelemetryProbe {
        token: Some("denied"),
        origin: Some(ORIGIN),
        status: StatusCode::FORBIDDEN,
    },
    TelemetryProbe {
        token: Some(SERVICE),
        origin: Some(ORIGIN),
        status: StatusCode::UNAUTHORIZED,
    },
    TelemetryProbe {
        token: Some(TOKEN),
        origin: None,
        status: StatusCode::FORBIDDEN,
    },
    TelemetryProbe {
        token: Some(TOKEN),
        origin: Some("https://foreign.fixture.test"),
        status: StatusCode::FORBIDDEN,
    },
    TelemetryProbe {
        token: Some(TOKEN),
        origin: Some(ORIGIN),
        status: StatusCode::OK,
    },
];

async fn assert_telemetry_probe(f: &Fixture, url: &str, batch: &Value, probe: TelemetryProbe) {
    let mut request = f.http.post(url).json(batch);
    if let Some(token) = probe.token {
        request = request.bearer_auth(token);
    }
    if let Some(origin) = probe.origin {
        request = request.header("Origin", origin);
    }
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), probe.status);
    if probe.status == StatusCode::OK {
        assert_eq!(response.json::<Value>().await.unwrap()["accepted"], 1);
    }
}

#[tokio::test]
async fn frontend_telemetry_requires_authorized_principal_and_origin() {
    let f = Fixture::start().await;
    let url = format!("{}{API}/telemetry", f.base);
    let batch = json!({"events":[{"id":"fixture","name":"app.start","level":"info",
        "occurredAt":"2026-01-01T00:00:00Z","route":"dashboard"}]});
    for probe in TELEMETRY_PROBES {
        assert_telemetry_probe(&f, &url, &batch, *probe).await;
    }
    f.db.close().await;
}

fn known_gitlab_fixture_reply(token: &str) -> Option<(StatusCode, Value)> {
    match token {
        "expired-fixture-token" => Some((
            StatusCode::UNAUTHORIZED,
            json!({"error":"invalid_token","error_description":"Token is expired. You can either do re-authorization or token refresh.","detail":"fixture-body-marker"}),
        )),
        "revoked-fixture-token" => {
            Some((StatusCode::UNAUTHORIZED, json!({"error":"revoked_token"})))
        }
        "valid-fixture-token" => Some((
            StatusCode::OK,
            json!({"id":42,"username":"fixture","name":"Fixture","email":"fixture@example.test"}),
        )),
        _ => None,
    }
}

fn gitlab_fixture_reply(token: Option<&str>) -> (StatusCode, Value) {
    if let Some(known) = token.and_then(known_gitlab_fixture_reply) {
        return known;
    }
    if token == Some("denied-fixture-token") {
        return (
            StatusCode::FORBIDDEN,
            json!({"message":"fixture-body-marker"}),
        );
    }
    (
        StatusCode::UNAUTHORIZED,
        json!({"message":"401 Unauthorized"}),
    )
}

async fn gitlab_verification_fixture(headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let token = headers
        .get("private-token")
        .and_then(|header| header.to_str().ok());
    let (status, data) = gitlab_fixture_reply(token);
    (status, Json(data))
}

async fn start_gitlab_verification(f: &mut Fixture) -> String {
    let (origin, task) =
        serve(Router::new().route("/api/v4/user", get(gitlab_verification_fixture))).await;
    f.tasks.push(task);
    origin
}

async fn stored_gitlab_verification_case(f: &Fixture, origin: String) -> (String, Value) {
    let mut payload = json!({"provider":"gitlab","auth_type":"private_token",
        "alias":"verification-fixture","base_url":origin,"credential":"unknown-fixture-token"});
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
    payload["account_id"] = account["id"].clone();
    payload["draft_revision"] = json!("fixture:1");
    (path, payload)
}

async fn assert_stored_gitlab_rejection(f: &Fixture, path: &str) {
    let error = f
        .mutate(
            reqwest::Method::POST,
            path,
            json!({}),
            StatusCode::BAD_GATEWAY,
        )
        .await;
    assert_eq!(error["error"]["code"], "provider_token_rejected");
    assert_eq!(error["error"]["provider_status"], 401);
    assert_eq!(error["error"]["status"], 502);
}

async fn assert_gitlab_candidate_denial(
    f: &Fixture,
    payload: &mut Value,
    token: &str,
    code: &str,
    status: u16,
) {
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

async fn assert_gitlab_candidate_denials(f: &Fixture, payload: &mut Value) {
    for (token, code, status) in [
        ("expired-fixture-token", "provider_token_expired", 401),
        ("revoked-fixture-token", "provider_token_revoked", 401),
        ("denied-fixture-token", "provider_permission_denied", 403),
    ] {
        assert_gitlab_candidate_denial(f, payload, token, code, status).await;
    }
}

async fn assert_valid_gitlab_candidate(f: &Fixture, mut payload: Value) {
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
}

#[tokio::test]
async fn account_verification_preserves_provider_evidence_and_panel_identity() {
    let mut f = Fixture::start().await;
    let origin = start_gitlab_verification(&mut f).await;
    let (path, mut payload) = stored_gitlab_verification_case(&f, origin).await;
    assert_stored_gitlab_rejection(&f, &path).await;
    assert_gitlab_candidate_denials(&f, &mut payload).await;
    assert_valid_gitlab_candidate(&f, payload).await;
    assert_eq!(f.get("/identity").await["authenticated"], true);
    assert_stored_gitlab_rejection(&f, &path).await;
    assert_eq!(f.get("/accounts").await["count"], 1);
    f.db.close().await;
}

async fn fixture_signoz_account(f: &Fixture) -> crate::accounts::AccountPublic {
    f.admin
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
        .unwrap()
}

async fn enable_signoz_grant(
    f: &Fixture,
    account: &crate::accounts::AccountPublic,
) -> (Value, Value) {
    let policy = f.get("/settings/signoz").await;
    assert_eq!(policy["grants"], json!([]));
    let grant = json!({"account_id":account.id,"account_revision":account.updated_at,
        "test_notifications_enabled":false});
    let enabled = json!({"grants":[grant],"revision":policy["revision"]});
    let saved = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/signoz",
            enabled.clone(),
            StatusCode::OK,
        )
        .await;
    assert_eq!(saved["grants"][0]["account_id"], account.id);
    assert_eq!(saved["grants"][0]["test_notifications_enabled"], false);
    (enabled, saved)
}

async fn assert_signoz_stale_changes(
    f: &Fixture,
    account: &crate::accounts::AccountPublic,
    enabled: Value,
    saved: &Value,
) {
    f.mutate(
        reqwest::Method::PUT,
        "/settings/signoz",
        enabled,
        StatusCode::CONFLICT,
    )
    .await;
    let stale = json!({"grants":[{"account_id":account.id,
        "account_revision":"obsolete","test_notifications_enabled":true}],
        "revision":saved["revision"]});
    f.mutate(
        reqwest::Method::PUT,
        "/settings/signoz",
        stale,
        StatusCode::CONFLICT,
    )
    .await;
}

async fn update_signoz_notification_delivery(
    f: &Fixture,
    account: &crate::accounts::AccountPublic,
    saved: &Value,
) -> Value {
    let delivery = json!({"grants":[{"account_id":account.id,
        "account_revision":account.updated_at,"test_notifications_enabled":true}],
        "revision":saved["revision"]});
    let saved = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/signoz",
            delivery,
            StatusCode::OK,
        )
        .await;
    assert_eq!(saved["grants"][0]["test_notifications_enabled"], true);
    saved
}

async fn revoke_signoz_grants(f: &Fixture, saved: &Value) {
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

#[tokio::test]
async fn admin_signoz_policy_is_account_scoped_and_revision_checked() {
    let f = Fixture::start().await;
    let account = fixture_signoz_account(&f).await;
    let (enabled, saved) = enable_signoz_grant(&f, &account).await;
    assert_signoz_stale_changes(&f, &account, enabled, &saved).await;
    let saved = update_signoz_notification_delivery(&f, &account, &saved).await;
    revoke_signoz_grants(&f, &saved).await;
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

fn grafana_update_from(snapshot: &serde_json::Value) -> serde_json::Value {
    json!({
        "enabled_categories":snapshot["enabled_categories"],
        "default_write_permission":snapshot["default_write_permission"],
        "inline_approval_enabled":snapshot["inline_approval_enabled"],
        "inline_approval_minutes":snapshot["inline_approval_minutes"],
        "write_permissions":snapshot["write_permissions"],
        "disabled_tools":snapshot["disabled_tools"],
        "revision":snapshot["revision"]
    })
}

async fn grafana_set_mode(f: &Fixture, previous: &Value, mode: &str) -> Value {
    let mut update = grafana_update_from(previous);
    update["default_write_permission"] = json!(mode);
    f.mutate(
        reqwest::Method::PUT,
        "/settings/grafana",
        update,
        StatusCode::OK,
    )
    .await
}

async fn assert_grafana_ask_mode(f: &Fixture) -> Value {
    let initial = f.get("/settings/grafana").await;
    let interactive = grafana_set_mode(f, &initial, "ask").await;
    assert_eq!(interactive["default_write_permission"], "ask");
    assert_eq!(interactive["published_tools"].as_array().unwrap().len(), 35);
    assert_eq!(interactive["effective_tools"].as_array().unwrap().len(), 26);
    interactive
}

async fn assert_grafana_allow_mode(f: &Fixture, previous: &Value) -> Value {
    let automatic = grafana_set_mode(f, previous, "allow").await;
    assert_eq!(automatic["default_write_permission"], "allow");
    assert_eq!(automatic["published_tools"], automatic["effective_tools"]);
    automatic
}

async fn assert_grafana_granular_mode(f: &Fixture, previous: &Value) -> Value {
    let mut update = grafana_update_from(previous);
    update["default_write_permission"] = json!("deny");
    update["write_permissions"] = json!({
        "grafana_update_dashboard":"ask", "grafana_create_folder":"allow",
        "grafana_alerting_rules_write":"deny"
    });
    let overrides = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/grafana",
            update,
            StatusCode::OK,
        )
        .await;
    assert_eq!(overrides["published_tools"].as_array().unwrap().len(), 35);
    assert_grafana_granular_exposure(&overrides);
    overrides
}

fn assert_grafana_granular_exposure(overrides: &Value) {
    let tools = overrides["effective_tools"].as_array().unwrap();
    assert!(tools.iter().any(|name| name == "grafana_create_folder"));
    assert!(!tools.iter().any(|name| name == "grafana_update_dashboard"));
    assert_eq!(
        overrides["write_permissions"]["grafana_update_dashboard"],
        "ask"
    );
}

async fn verify_grafana_write_modes(f: &Fixture) -> Value {
    let interactive = assert_grafana_ask_mode(f).await;
    let automatic = assert_grafana_allow_mode(f, &interactive).await;
    assert_grafana_granular_mode(f, &automatic).await
}

async fn reject_grafana_payload(f: &Fixture, payload: Value) {
    f.mutate(
        reqwest::Method::PUT,
        "/settings/grafana",
        payload,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
}

async fn verify_grafana_strict_rejections(f: &Fixture, current: &Value) {
    // The full current contract is mandatory. Retired and partial writes fail.
    let mut retired = grafana_update_from(current);
    retired["writes_enabled"] = json!(true);
    reject_grafana_payload(f, retired).await;
    let mut partial = grafana_update_from(current);
    partial.as_object_mut().unwrap().remove("disabled_tools");
    reject_grafana_payload(f, partial).await;
    let mut invalid = grafana_update_from(current);
    invalid["write_permissions"] = json!({"grafana_query_prometheus":"allow"});
    reject_grafana_payload(f, invalid).await;
    assert_eq!(
        f.get("/settings/grafana").await["revision"],
        current["revision"]
    );
}

async fn verify_grafana_write_policy(f: &Fixture) {
    let current = verify_grafana_write_modes(f).await;
    verify_grafana_strict_rejections(f, &current).await;
}

async fn assert_grafana_revision_rejected(f: &Fixture, request: Value) {
    f.mutate(
        reqwest::Method::PUT,
        "/settings/grafana",
        request,
        StatusCode::CONFLICT,
    )
    .await;
}

async fn restrict_grafana_inventory(f: &Fixture, initial: &Value) -> Value {
    let mut disable = grafana_update_from(initial);
    disable["enabled_categories"] = json!(["SQL"]);
    disable["disabled_tools"] = json!(["grafana_query_sql"]);
    let after = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/grafana",
            disable.clone(),
            StatusCode::OK,
        )
        .await;
    assert_eq!(after["revision"], initial["revision"].as_i64().unwrap() + 1);
    assert_grafana_revision_rejected(f, disable).await;
    after
}

fn assert_grafana_sql_tool_is_disabled(saved: &Value) {
    assert_eq!(saved["disabled_tools"], json!(["grafana_query_sql"]));
    assert!(
        !saved["effective_tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool == "grafana_query_sql")
    );
}

async fn update_grafana_inline_approval(f: &Fixture, previous: &Value) -> Value {
    let mut request = grafana_update_from(previous);
    request["inline_approval_minutes"] = json!(30);
    let saved = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/grafana",
            request,
            StatusCode::OK,
        )
        .await;
    assert_grafana_sql_tool_is_disabled(&saved);
    saved
}

async fn reject_unknown_grafana_inventory(f: &Fixture, saved: &Value) {
    for (field, invalid_value) in [
        ("disabled_tools", json!(["unknown"])),
        ("enabled_categories", json!(["unknown"])),
    ] {
        let mut request = grafana_update_from(saved);
        request[field] = invalid_value;
        f.mutate(
            reqwest::Method::PUT,
            "/settings/grafana",
            request,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
}

async fn restore_grafana_inventory(f: &Fixture, initial: &Value, saved: &Value) {
    // Restore the original core module catalog before exercising writes.
    let mut restore = grafana_update_from(saved);
    restore["enabled_categories"] = initial["enabled_categories"].clone();
    restore["disabled_tools"] = json!([]);
    f.mutate(
        reqwest::Method::PUT,
        "/settings/grafana",
        restore,
        StatusCode::OK,
    )
    .await;
}

async fn verify_grafana_admin_policy(f: &Fixture) {
    let initial = f.get("/settings/grafana").await;
    assert_eq!(initial["available_tools"].as_array().unwrap().len(), 149);
    assert_eq!(initial["effective_tools"].as_array().unwrap().len(), 26);
    let restricted = restrict_grafana_inventory(f, &initial).await;
    let saved = update_grafana_inline_approval(f, &restricted).await;
    reject_unknown_grafana_inventory(f, &saved).await;
    restore_grafana_inventory(f, &initial, &saved).await;
    verify_grafana_write_policy(f).await;
}

async fn assert_forged_cookie_is_not_identity(f: &Fixture) {
    let response = f
        .http
        .get(format!("{}{API}/dashboard", f.base))
        .header("cookie", "session=forged")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn assert_denied_bearer_is_not_identity(f: &Fixture) {
    let response = f
        .http
        .get(format!("{}{API}/identity", f.base))
        .bearer_auth("denied")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

async fn verify_panel_identity(f: &Fixture) {
    assert_forged_cookie_is_not_identity(f).await;
    assert_denied_bearer_is_not_identity(f).await;
    assert_eq!(
        f.get("/identity").await,
        json!({"authenticated":true,"username":"Fixture User","subject":"fixture-sub"})
    );
    assert_eq!(f.get("/bootstrap").await["node"]["id"], "fixture-node");
}

fn github_account_create_payload() -> Value {
    json!({"provider":"github","auth_type":"github_token",
        "alias":"Fixture","credential":"fixture-secret"})
}

async fn assert_external_bearer_cannot_create_account(f: &Fixture, payload: &Value) {
    let response = f
        .http
        .post(format!("{}{API}/accounts", f.base))
        .bearer_auth(TOKEN)
        .json(payload)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

async fn create_fixture_github_account(f: &Fixture, payload: &Value) -> Value {
    assert_external_bearer_cannot_create_account(f, payload).await;
    let account = f
        .mutate(
            reqwest::Method::POST,
            "/accounts",
            payload.clone(),
            StatusCode::CREATED,
        )
        .await;
    assert!(account.get("credential").is_none());
    assert_eq!(f.get("/accounts").await["count"], 1);
    account
}

fn github_identity_change(payload: &Value, account: &Value) -> (Value, Value) {
    let mut change = payload.clone();
    change["alias"] = json!("renamed");
    change["credential"] = json!("");
    let identity = json!({"name":"Fixture User","email":"commit@example.test"});
    change["commit_identity"] = identity.clone();
    change["expected_updated_at"] = account["updated_at"].clone();
    (change, identity)
}

async fn assert_unchanged_credential_and_identity(f: &Fixture, identity: &Value) {
    // No browser/admin credential read: local disposable storage only.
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
        *identity
    );
}

async fn update_fixture_github_account(f: &Fixture, payload: &Value, account: &Value) -> String {
    let (change, identity) = github_identity_change(payload, account);
    let path = format!("/accounts/github/{}", account["id"].as_str().unwrap());
    let saved = f
        .mutate(reqwest::Method::PUT, &path, change.clone(), StatusCode::OK)
        .await;
    assert_eq!(saved["alias"], "renamed");
    assert_eq!(saved["commit_identity"], identity);
    f.mutate(reqwest::Method::PUT, &path, change, StatusCode::CONFLICT)
        .await;
    assert_unchanged_credential_and_identity(f, &identity).await;
    path
}

async fn verify_panel_identity_and_accounts(f: &Fixture) {
    verify_panel_identity(f).await;
    let payload = github_account_create_payload();
    let account = create_fixture_github_account(f, &payload).await;
    let path = update_fixture_github_account(f, &payload, &account).await;
    assert_retired_private_routes_absent(f).await;
    f.mutate(reqwest::Method::DELETE, &path, json!({}), StatusCode::OK)
        .await;
    assert_eq!(f.get("/accounts").await["count"], 0);
}

fn configured_git_identity() -> Value {
    json!({"name":"Fixture Agent","email":"agent@example.test"})
}

fn general_settings_change(settings: &Value, configured: &Value) -> Value {
    json!({
        "expected_revision":settings["revision"],
        "reverse_idle_timeout_seconds":300.0,
        "browser_external_enabled":true,
        "browser_external_mcp_url":"https://example.test/mcp",
        "browser_extension_token":"fixture-browser-token",
        "browser_auto_disconnect_enabled":true,
        "browser_idle_timeout_seconds":720,
        "browser_profile_dir_name":"Profile A",
        "github_commit_identity":configured
    })
}

fn assert_saved_general_settings(saved: &Value, initial: &Value, configured: &Value) {
    assert_eq!(saved["browser"]["extension_token_configured"], true);
    assert_eq!(saved["github"]["commit_identity"], *configured);
    assert_eq!(
        saved["gitlab"]["commit_identity"],
        initial["gitlab"]["commit_identity"]
    );
}

async fn configure_general_settings(f: &Fixture, settings: &Value, configured: &Value) -> Value {
    let payload = general_settings_change(settings, configured);
    let updated = f
        .mutate(
            reqwest::Method::PUT,
            "/settings",
            payload.clone(),
            StatusCode::OK,
        )
        .await;
    assert_saved_general_settings(&updated, settings, configured);
    f.mutate(
        reqwest::Method::PUT,
        "/settings",
        payload,
        StatusCode::CONFLICT,
    )
    .await;
    updated
}

async fn verify_partial_settings_preservation(
    f: &Fixture,
    updated: &Value,
    configured: &Value,
) -> Value {
    let partial = f
        .mutate(
            reqwest::Method::PUT,
            "/settings",
            json!({
                "expected_revision":updated["revision"],
                "reverse_idle_timeout_seconds":300.0,"browser_external_enabled":false
            }),
            StatusCode::OK,
        )
        .await;
    assert_eq!(partial["browser"]["external_enabled"], false);
    assert_eq!(partial["browser"]["auto_disconnect_enabled"], true);
    assert_eq!(partial["browser"]["idle_timeout_seconds"], 720);
    assert_eq!(partial["browser"]["profile_dir_name"], "Profile A");
    assert_eq!(partial["github"]["commit_identity"], *configured);
    partial
}

async fn reject_invalid_settings_identity(f: &Fixture, partial: &Value) {
    f.mutate(
        reqwest::Method::PUT,
        "/settings",
        json!({
            "expected_revision":partial["revision"],"reverse_idle_timeout_seconds":300.0,
            "github_commit_identity":{"name":"Invalid","email":""}
        }),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(f.get("/settings").await["revision"], partial["revision"]);
}

async fn reset_general_settings_identity(f: &Fixture, partial: &Value) {
    let reset = f
        .mutate(
            reqwest::Method::PUT,
            "/settings",
            json!({
                "expected_revision":partial["revision"],"reverse_idle_timeout_seconds":300.0,
                "github_commit_identity":{"name":"","email":""}
            }),
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        reset["github"]["commit_identity"],
        json!({"name":"","email":""})
    );
}

async fn verify_general_admin_settings(f: &Fixture) {
    let settings = f.get("/settings").await;
    let empty = json!({"name":"","email":""});
    assert_eq!(settings["github"]["commit_identity"], empty);
    assert_eq!(settings["gitlab"]["commit_identity"], empty);
    let configured = configured_git_identity();
    let updated = configure_general_settings(f, &settings, &configured).await;
    let partial = verify_partial_settings_preservation(f, &updated, &configured).await;
    reject_invalid_settings_identity(f, &partial).await;
    reset_general_settings_identity(f, &partial).await;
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

async fn assert_server_terminal_and_job(f: &Fixture) {
    assert_eq!(f.get("/terminal").await["status"]["uid"], 1000);
    assert_eq!(
        f.get("/terminal/jobs/fixture").await["tail"]["cursor"],
        3616
    );
}

async fn mutate_server_jobs_and_workspace(f: &Fixture) {
    for (method, path) in [
        (reqwest::Method::POST, "/terminal/jobs/fixture/cancel"),
        (reqwest::Method::DELETE, "/terminal/jobs/fixture"),
        (
            reqwest::Method::POST,
            "/terminal/jobs/cleanup?older_than_hours=168",
        ),
        (reqwest::Method::DELETE, "/terminal/workspaces/fixture"),
    ] {
        f.mutate(method, path, json!({}), StatusCode::OK).await;
    }
}

async fn verify_server_job_lifecycle(f: &Fixture) {
    assert_server_terminal_and_job(f).await;
    mutate_server_jobs_and_workspace(f).await;
}

async fn assert_and_create_analysis_project(f: &Fixture) {
    assert_eq!(
        f.get("/analysis/projects/ghp_fixture").await["programs"][0]["name"],
        "fixture.elf"
    );
    f.mutate(
        reqwest::Method::POST,
        "/analysis/projects",
        json!({"name":"Fixture"}),
        StatusCode::OK,
    )
    .await;
}

async fn close_analysis_project_lifecycle(f: &Fixture) {
    for path in [
        "/analysis/projects/ghp_fixture/open",
        "/analysis/projects/ghp_fixture/release",
    ] {
        f.mutate(reqwest::Method::POST, path, json!({}), StatusCode::OK)
            .await;
    }
    f.mutate(
        reqwest::Method::DELETE,
        "/analysis/projects/ghp_fixture",
        json!({}),
        StatusCode::OK,
    )
    .await;
}

async fn verify_analysis_project_lifecycle(f: &Fixture) {
    assert_and_create_analysis_project(f).await;
    close_analysis_project_lifecycle(f).await;
}

async fn assert_analysis_worker_inventory(f: &Fixture) {
    assert_eq!(f.get("/analysis/workers").await["count"], 1);
    assert_eq!(f.get("/analysis/workers/0").await["worker_index"], 0);
    assert_eq!(f.get("/analysis/workers/0/heap").await["max_heap_mb"], 4096);
}

async fn configure_analysis_worker(f: &Fixture) {
    f.mutate(
        reqwest::Method::PUT,
        "/analysis/workers/0",
        json!({"enabled":false}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        reqwest::Method::PUT,
        "/analysis/workers/0/heap",
        json!({"max_heap_mb":4096}),
        StatusCode::OK,
    )
    .await;
}

async fn operate_analysis_worker(f: &Fixture) {
    for operation in ["hard-stop", "start", "clear-queue", "recover"] {
        f.mutate(
            reqwest::Method::POST,
            &format!("/analysis/workers/0/{operation}"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    }
}

async fn verify_analysis_worker_administration(f: &Fixture) {
    assert_analysis_worker_inventory(f).await;
    configure_analysis_worker(f).await;
    operate_analysis_worker(f).await;
}

async fn verify_analysis_coverage_reconciliation(f: &Fixture) {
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
}

async fn verify_browser_configuration(f: &Fixture) {
    assert_eq!(f.get("/browser/state").await["running"], true);
    f.mutate(
        reqwest::Method::PUT,
        "/browser/theme",
        json!({"color_scheme":"dark"}),
        StatusCode::OK,
    )
    .await;
    verify_browser_tab_limits(f).await;
}

async fn verify_browser_tab_limits(f: &Fixture) {
    for (limit, expected) in [(2, StatusCode::OK), (0, StatusCode::UNPROCESSABLE_ENTITY)] {
        f.mutate(
            reqwest::Method::PUT,
            "/browser/tabs/policy",
            json!({"max_tabs":limit,"idle_close_enabled":true,"idle_timeout_seconds":300}),
            expected,
        )
        .await;
    }
}

async fn assert_browser_remote_debug(f: &Fixture) {
    let debug = f
        .mutate(
            reqwest::Method::POST,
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
}

async fn assert_browser_control_operations(f: &Fixture) {
    for operation in ["hard-stop", "restart"] {
        f.mutate(
            reqwest::Method::POST,
            &format!("/browser/{operation}"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    }
}

async fn verify_browser_viewport_and_controls(f: &Fixture) {
    let viewport = f
        .mutate(
            reqwest::Method::PUT,
            "/browser/viewport",
            json!({"page_id":"fixture-page","width":800,"height":600}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(viewport["viewport_revision"], 1);
    assert_browser_remote_debug(f).await;
    assert_browser_control_operations(f).await;
}

async fn verify_removed_browser_routes(f: &Fixture) {
    for legacy in [
        "/browser/external/status",
        "/browser/external/connect",
        "/browser/external/disconnect",
        "/browser/external/reset",
    ] {
        assert_eq!(
            f.req(reqwest::Method::GET, legacy)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
}

async fn verify_browser_owner_outage(f: &Fixture) {
    let before = f.provider.calls.lock().await.len();
    f.active.lock().await.remove("playwright");
    assert_eq!(
        f.req(reqwest::Method::GET, "/browser/state")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(before, f.provider.calls.lock().await.len());
    f.active.lock().await.insert("playwright".into());
    assert_eq!(f.get("/browser/state").await["running"], true);
}

fn multipart_fixture_upload(content: &str) -> String {
    format!(
        "--fixture\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.txt\"\r\nContent-Type: text/plain\r\n\r\n{content}\r\n--fixture\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\nproject\r\n--fixture--\r\n"
    )
}

async fn send_fixture_upload(f: &Fixture, content: &str) -> StatusCode {
    f.req(reqwest::Method::POST, "/files/upload")
        .header("content-type", "multipart/form-data; boundary=fixture")
        .body(multipart_fixture_upload(content))
        .send()
        .await
        .unwrap()
        .status()
}

async fn verify_workspace_upload_roundtrip(f: &Fixture) {
    assert_eq!(send_fixture_upload(f, "test-content").await, StatusCode::OK);
    let listing = f.get("/files?path=project").await;
    assert_eq!(listing["listing"]["entries"][0]["name"], "fixture.txt");
    let downloaded = f
        .req(
            reqwest::Method::GET,
            "/files/download?path=project/fixture.txt",
        )
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(downloaded, "test-content");
}

async fn assert_unreadable_workspace_path(f: &Fixture, path: &str) {
    let response = f
        .req(
            reqwest::Method::GET,
            &format!("/files/download?path={path}"),
        )
        .send()
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::OK);
}

async fn verify_workspace_path_confinement(f: &Fixture) {
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/passwd", f.root.path().join("workspace/escape")).unwrap();
    assert_unreadable_workspace_path(f, "escape").await;
    assert_unreadable_workspace_path(f, "../db.sqlite").await;
}

async fn verify_workspace_file_access(f: &Fixture) {
    verify_workspace_upload_roundtrip(f).await;
    assert_eq!(
        send_fixture_upload(f, "must-not-overwrite").await,
        StatusCode::BAD_REQUEST
    );
    verify_workspace_path_confinement(f).await;
    f.mutate(
        reqwest::Method::DELETE,
        "/files?path=project/fixture.txt",
        json!({}),
        StatusCode::OK,
    )
    .await;
}

async fn assert_gateway_realtime_snapshots(f: &Fixture, socket: &mut FixtureSocket) {
    let subscription = json!({"type":"subscribe","topics":["gateway.calls"]}).to_string();
    assert_gateway_realtime_ready(f, socket, &subscription).await;
    f.prime_gateway().await;
    assert_eq!(read_ws(socket).await["type"], "snapshot");
}

async fn send_gateway_socket_command(socket: &mut FixtureSocket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn assert_gateway_realtime_commands(socket: &mut FixtureSocket) {
    send_gateway_socket_command(socket, json!({"type":"subscribe","topic":"invalid"})).await;
    assert_eq!(read_ws(socket).await["code"], "invalid_topic");
    send_gateway_socket_command(socket, json!({"type":"ping"})).await;
    assert_eq!(read_ws(socket).await["type"], "pong");
}

async fn assert_short_lived_socket_closes(f: &Fixture) {
    let mut socket = f.ws("fixture-short").await;
    assert_eq!(read_ws(&mut socket).await["type"], "ready");
    let close = tokio::time::timeout(Duration::from_secs(4), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(close,Message::Close(Some(frame)) if u16::from(frame.code)==4401));
}

async fn verify_gateway_realtime_reconciliation(f: &Fixture) {
    let mut socket = f.ws(TOKEN).await;
    assert_gateway_realtime_snapshots(f, &mut socket).await;
    assert_gateway_realtime_commands(&mut socket).await;
    assert_short_lived_socket_closes(f).await;
}

#[tokio::test]
async fn admin_hand_calls_files_coverage_and_realtime() {
    let fixture = Fixture::start_with_gateway().await;
    verify_server_job_lifecycle(&fixture).await;
    verify_analysis_project_lifecycle(&fixture).await;
    verify_analysis_worker_administration(&fixture).await;
    verify_analysis_coverage_reconciliation(&fixture).await;
    verify_browser_configuration(&fixture).await;
    verify_browser_viewport_and_controls(&fixture).await;
    verify_removed_browser_routes(&fixture).await;
    verify_browser_owner_outage(&fixture).await;
    verify_workspace_file_access(&fixture).await;
    verify_gateway_realtime_reconciliation(&fixture).await;
    fixture.db.close().await;
}

#[tokio::test]
async fn reverse_coverage_uses_selected_analyzer_vocabulary_without_legacy_calls() {
    let fixture = Fixture::start().await;
    let params = crate::snapshots::CoverageParameters {
        project_id: "ghp_fixture".into(),
        program: "fixture.elf".into(),
        full: false,
    };
    let command = crate::snapshots::coverage(&fixture.admin.hands, &params)
        .await
        .unwrap();
    assert_eq!(command["evaluated_functions"], 50);
    *fixture.provider.analysis_mode.lock().await = "standard".into();
    let standard = crate::snapshots::coverage(&fixture.admin.hands, &params)
        .await
        .unwrap();
    assert_same_coverage_count(&command, &standard);
    let calls = fixture.provider.calls.lock().await.clone();
    assert_coverage_fixture_calls(&calls);
    fixture.db.close().await;
}

fn assert_coverage_fixture_calls(calls: &[(String, Value)]) {
    assert!(calls.iter().any(|(name, _)| name == "query_actions"));
    assert!(calls.iter().any(|(name, _)| name == "query_functions"));
    assert!(
        calls
            .iter()
            .any(|(name, _)| name == "function_quality_read")
    );
    assert!(calls.iter().all(|(name, _)| !matches!(
        name.as_str(),
        "get_action_count" | "list_actions_enhanced" | "measure_action_documentation"
    )));
}

fn assert_same_coverage_count(command: &Value, standard: &Value) {
    assert_eq!(
        standard["evaluated_functions"],
        command["evaluated_functions"]
    );
}

fn fixture_operation<'a>(name: &'a str, args: &'a Value) -> Result<&'a str, ErrorData> {
    Ok(match name {
        "project_read"
        | "job_query"
        | "job_control"
        | "project_session"
        | "project_create"
        | "project_delete"
        | "program_read"
        | "worker_control"
        | "worker_read"
        | "action_quality_read"
        | "function_quality_read" => args["operation"]
            .as_str()
            .ok_or_else(|| ErrorData::invalid_params("Closed fixture operation required", None))?,
        _ => name,
    })
}

/// Read/write the Server's authoritative owner policy through its protected
/// admin route, never through the Panel cache or legacy settings table.
fn server_owner_policy_request(
    http: &Client,
    method: reqwest::Method,
    url: &str,
) -> reqwest::RequestBuilder {
    http.request(method, url)
        .header(reqwest::header::HOST, "server-mcp-hand:8000")
        .bearer_auth("fixture-token")
}

async fn server_owner_policy_revision(http: &Client, url: &str) -> i64 {
    let policy: Value = server_owner_policy_request(http, reqwest::Method::GET, url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    policy["revision"].as_i64().unwrap()
}

fn assert_server_policy_limit_response(response: &Value, revision: i64, seconds: u64) {
    assert_eq!(response["revision"].as_i64(), Some(revision + 1));
    assert_eq!(
        response["policy"]["max_exec_timeout_seconds"].as_u64(),
        Some(seconds)
    );
}

async fn set_server_owner_exec_limit(origin: &str, seconds: u64) {
    let client = Client::builder().no_proxy().build().unwrap();
    let url = format!("{origin}/internal/server/terminal-policy");
    let revision = server_owner_policy_revision(&client, &url).await;
    let payload = json!({"revision":revision,"policy":{
        "max_concurrent_processes":1,
        "max_exec_timeout_seconds":seconds,
        "max_job_runtime_seconds":30
    }});
    let updated = server_owner_policy_request(&client, reqwest::Method::PUT, &url)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let next: Value = updated.json().await.unwrap();
    assert_server_policy_limit_response(&next, revision, seconds);
}

fn isolated_server_fixture_origin() -> String {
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
    origin
}

async fn assert_disposable_server_discovery(origin: &str) {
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
}

async fn assert_server_workspace_present(f: &Fixture, id: &str, expected_present: bool) {
    let overview = f.get("/terminal").await;
    let present = overview["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .any(|workspace| workspace["workspace_id"] == id);
    assert_eq!(present, expected_present);
}

async fn assert_authoritative_server_exec_limit(f: &Fixture, id: &str) {
    let result = f
        .admin
        .hands
        .call(
            "server",
            "terminal_exec",
            json!({
                "workspace_id":id,"command":"true","timeout_seconds":100
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        result["timeout_seconds"].as_f64(),
        Some(6.0),
        "Server must use the authoritative Server-owned PostgreSQL policy"
    );
}

async fn verify_server_policy_execution(f: &Fixture, origin: &str, id: &str) {
    set_server_owner_exec_limit(origin, 6).await;
    assert_server_workspace_present(f, id, false).await;
    f.admin
        .hands
        .call("server", "workspace_create", json!({"workspace_id":id}))
        .await
        .unwrap();
    assert_authoritative_server_exec_limit(f, id).await;
    set_server_owner_exec_limit(origin, 10).await;
    assert_server_workspace_present(f, id, true).await;
}

async fn start_server_panel_job(f: &Fixture, id: &str) -> String {
    let job = f
        .admin
        .hands
        .call(
            "server",
            "job_start",
            json!({
                "workspace_id":id,"command":"printf panel-wire-ok; sleep 20","timeout_seconds":30
            }),
        )
        .await
        .unwrap();
    job["job_id"].as_str().unwrap().to_owned()
}

async fn assert_server_panel_job_tail(f: &Fixture, job_id: &str) {
    let path = format!("/terminal/jobs/{job_id}");
    for _ in 0..20 {
        let response = f.get(&path).await;
        assert_eq!(response["job"]["job_id"], job_id);
        if response["tail"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("panel-wire-ok")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("expected output of the real Server job was not observed");
}

async fn assert_server_cancelled_job(f: &Fixture, path: &str) {
    let response = f
        .mutate(
            reqwest::Method::POST,
            &format!("{path}/cancel"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(response["state"], "cancelled");
}

async fn assert_server_job_cleanup(f: &Fixture, path: &str) {
    assert_eq!(
        f.mutate(reqwest::Method::DELETE, path, json!({}), StatusCode::OK)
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
}

async fn cancel_and_delete_server_panel_job(f: &Fixture, job_id: &str) {
    let path = format!("/terminal/jobs/{job_id}");
    assert_server_cancelled_job(f, &path).await;
    assert_server_job_cleanup(f, &path).await;
}

async fn delete_server_panel_workspace(f: &Fixture, id: &str) {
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
    assert_server_workspace_present(f, id, false).await;
}

/// Exercised by Server's real isolated wire fixture. This test never accepts
/// production destinations or credentials.
#[tokio::test]
#[ignore = "requires the disposable native Server HTTP fixture"]
async fn server_panel_wire() {
    let origin = isolated_server_fixture_origin();
    assert_disposable_server_discovery(&origin).await;
    let fixture = Fixture::start_at(Some(&format!("{origin}/mcp"))).await;
    let workspace_id = "panel-admin-contract";
    verify_server_policy_execution(&fixture, &origin, workspace_id).await;
    let job_id = start_server_panel_job(&fixture, workspace_id).await;
    assert_server_panel_job_tail(&fixture, &job_id).await;
    cancel_and_delete_server_panel_job(&fixture, &job_id).await;
    delete_server_panel_workspace(&fixture, workspace_id).await;
    fixture.db.close().await;
}

mod fanout;

fn approved_skills_import_files() -> std::collections::BTreeMap<String, Vec<u8>> {
    [
        (".agents/plugins/marketplace.json",
            r#"{"plugins":[{"name":"fixture","source":{"source":"local","path":"plugins/fixture"}}]}"#),
        ("plugins/fixture/plugin.json", r#"{"name":"fixture","version":"1","skills":"skills"}"#),
        ("plugins/fixture/skills/demo/SKILL.md",
            "---\nname: demo\ndescription: Fixture skill\n---\nApproved instructions.\n"),
    ].into_iter().map(|(path, data)|
        (path.to_owned(), data.as_bytes().to_vec())).collect()
}

async fn register_approved_skill_source(f: &Fixture) -> Value {
    let source = json!({"id":"fixture","kind":"github",
        "repository":"example/workflows","marketplace_root":""});
    let created = f
        .mutate(
            reqwest::Method::POST,
            "/skills/sources",
            source,
            StatusCode::OK,
        )
        .await;
    assert_eq!(created["generation"], 0);
    created
}

async fn seed_approved_skills_fixture(f: &Fixture) -> String {
    use briareus_skills_registry::{SourceSpec, import_files};
    let created = register_approved_skill_source(f).await;
    let source: SourceSpec = serde_json::from_value(created["source"].clone()).unwrap();
    let snapshot = import_files(source, "b".repeat(40), approved_skills_import_files()).unwrap();
    let digest = snapshot.digest().unwrap();
    let stored = f
        .skills_store
        .replace_content("fixture", 0, snapshot)
        .await
        .unwrap();
    assert_eq!(stored.active.as_deref(), Some(digest.as_str()));
    digest
}

fn approved_skill_source_request() -> Value {
    json!({"id":"fixture","kind":"github",
        "repository":"example/workflows","marketplace_root":""})
}

async fn assert_anonymous_skill_registration_denied(f: &Fixture) {
    let response = f
        .http
        .post(format!("{}{API}/skills/sources", f.base))
        .json(&approved_skill_source_request())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn skills_admin_and_private_reader_boundary() {
    let fixture = Fixture::start().await;
    assert_anonymous_skill_registration_denied(&fixture).await;
    let digest = seed_approved_skills_fixture(&fixture).await;
    check_skills_private_reads(&fixture, &digest).await;
    check_skills_disable(&fixture, &digest).await;
    check_skills_reenable(&fixture).await;
}

fn private_skill_sources(f: &Fixture) -> String {
    format!("{}/internal/skills/sources", f.base)
}

fn private_skill_read_url(f: &Fixture, digest: &str) -> String {
    format!(
        "{}/fixture/read?revision={digest}&package=fixture&name=demo&path=SKILL.md",
        private_skill_sources(f)
    )
}

async fn assert_private_skill_sources_authorized(f: &Fixture) {
    let source = private_skill_sources(f);
    let unauthorized = f.http.get(&source).bearer_auth(TOKEN).send().await.unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let response = f
        .http
        .get(&source)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()[0]["source"],
        "fixture"
    );
}

async fn assert_approved_skills_review(f: &Fixture, digest: &str) {
    let review = f
        .get(&format!("/skills/sources/fixture/review?revision={digest}"))
        .await;
    assert_eq!(review[0]["name"], "demo");
}

async fn assert_private_approved_skill_read(f: &Fixture, digest: &str) {
    let response = f
        .http
        .get(private_skill_read_url(f, digest))
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.json::<Value>().await.unwrap()["data"]
            .as_str()
            .unwrap()
            .contains("Approved instructions.")
    );
}

async fn check_skills_private_reads(f: &Fixture, digest: &str) {
    assert_private_skill_sources_authorized(f).await;
    assert_approved_skills_review(f, digest).await;
    assert_private_approved_skill_read(f, digest).await;
}

const SKILL_VISIBILITY: &str = "/skills/sources/fixture/visibility";

async fn change_skill_visibility(
    f: &Fixture,
    generation: u64,
    target: Value,
    enabled: bool,
    expected: StatusCode,
) -> Value {
    f.mutate(
        reqwest::Method::PUT,
        SKILL_VISIBILITY,
        json!({
            "generation":generation,"target":target,"enabled":enabled,
        }),
        expected,
    )
    .await
}

async fn disable_fixture_skill(f: &Fixture) {
    let disabled = change_skill_visibility(
        f,
        1,
        json!({"kind":"skill","package":"fixture","name":"demo"}),
        false,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        disabled["settings"]["disabled_skills"],
        json!(["fixture/demo"])
    );
}

async fn assert_disabled_skill_absent_from_bootstrap(f: &Fixture) {
    let bootstrap = format!("{}/fixture/bootstrap", private_skill_sources(f));
    let response: Value = f
        .http
        .get(&bootstrap)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["skills"], json!([]));
}

async fn disable_source_and_package(f: &Fixture) {
    change_skill_visibility(
        f,
        2,
        json!({"kind":"skill","package":"fixture","name":"demo"}),
        true,
        StatusCode::OK,
    )
    .await;
    change_skill_visibility(
        f,
        3,
        json!({"kind":"package","package":"fixture"}),
        false,
        StatusCode::OK,
    )
    .await;
    change_skill_visibility(f, 4, json!({"kind":"source"}), false, StatusCode::OK).await;
}

async fn check_skills_disable(f: &Fixture, digest: &str) {
    disable_fixture_skill(f).await;
    assert_disabled_skill_absent_from_bootstrap(f).await;
    disable_source_and_package(f).await;
    let response = f
        .http
        .get(private_skill_read_url(f, digest))
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

async fn restore_source_and_package(f: &Fixture) {
    change_skill_visibility(f, 5, json!({"kind":"source"}), true, StatusCode::OK).await;
    change_skill_visibility(
        f,
        6,
        json!({"kind":"package","package":"fixture"}),
        true,
        StatusCode::OK,
    )
    .await;
}

async fn assert_restored_skill_is_visible(f: &Fixture) {
    let bootstrap = format!("{}/fixture/bootstrap", private_skill_sources(f));
    let visible: Value = f
        .http
        .get(bootstrap)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(visible["skills"].as_array().unwrap().len(), 1);
}

async fn assert_skills_revision_conflicts(f: &Fixture) {
    change_skill_visibility(
        f,
        7,
        json!({"kind":"package","package":"not-in-source"}),
        true,
        StatusCode::NOT_FOUND,
    )
    .await;
    change_skill_visibility(f, 6, json!({"kind":"source"}), true, StatusCode::CONFLICT).await;
    assert_eq!(f.skills_store.info("fixture").await.unwrap().generation, 7);
}

async fn check_skills_reenable(f: &Fixture) {
    restore_source_and_package(f).await;
    assert_restored_skill_is_visible(f).await;
    assert_skills_revision_conflicts(f).await;
}

async fn assert_local_skill_source_rejected(f: &Fixture) {
    let local = f
        .mutate(
            reqwest::Method::POST,
            "/skills/sources",
            json!({
                "id":"local-fixture","kind":"local","repository":"","marketplace_root":""
            }),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    assert!(local.get("error").is_some());
}

async fn assert_retired_skill_editor_routes_absent(f: &Fixture) {
    for (method, path) in [
        (reqwest::Method::POST, "/skills/sources/fixture/stage"),
        (reqwest::Method::POST, "/skills/sources/fixture/draft"),
        (reqwest::Method::POST, "/skills/sources/fixture/activate"),
        (reqwest::Method::PUT, "/skills/sources/fixture/settings"),
        (reqwest::Method::POST, "/skills/sources/fixture/export"),
        (reqwest::Method::DELETE, "/skills/sources/fixture/revision"),
        (reqwest::Method::GET, "/skills/permissions"),
        (reqwest::Method::PUT, "/skills/permissions/client"),
    ] {
        let response = f
            .req(method, path)
            .json(&json!({"generation":0}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn skills_retired_local_editor_policy_and_export_routes_fail_closed() {
    let fixture = Fixture::start().await;
    assert_local_skill_source_rejected(&fixture).await;
    assert_retired_skill_editor_routes_absent(&fixture).await;
    assert_eq!(fixture.get("/skills/sources").await, json!([]));
}

async fn assert_external_skills_bearers_rejected(f: &Fixture) {
    for (method, path) in [
        (reqwest::Method::GET, "/skills/sources"),
        (reqwest::Method::POST, "/skills/sources/fixture/import"),
        (reqwest::Method::POST, "/skills/sources/fixture/sync"),
        (reqwest::Method::PUT, "/skills/sources/fixture/visibility"),
    ] {
        let response = f
            .http
            .request(method, format!("{}{API}{path}", f.base))
            .bearer_auth(TOKEN)
            .header("Origin", ORIGIN)
            .json(&json!({"generation":0,"target":{"kind":"source"},"enabled":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
}

async fn assert_forged_skills_operator_rejected(f: &Fixture) {
    use briareus_skills_contracts::*;
    let bogus = f
        .req(reqwest::Method::POST, "/skills/sources/fixture/import")
        .header(SKILLS_OPERATOR_HEADER, principal_key("forged", "operator"))
        .json(&json!({"generation":0}))
        .send()
        .await
        .unwrap();
    assert_eq!(bogus.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn skills_mutating_routes_reject_external_bearers_and_fake_operator() {
    let fixture = Fixture::start().await;
    assert_external_skills_bearers_rejected(&fixture).await;
    assert_forged_skills_operator_rejected(&fixture).await;
    assert_eq!(fixture.get("/skills/sources").await, json!([]));
}

async fn assert_external_appium_route_rejected(
    fixture: &Fixture,
    method: reqwest::Method,
    path: &str,
) {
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
        assert_external_appium_route_rejected(&fixture, method, path).await;
    }
}

#[tokio::test]
async fn admin_ghidra_queue_queries_and_cancels_through_owner() {
    let f = Fixture::start_with_gateway().await;
    let page = f.get("/analysis/projects/ghp_fixture/jobs?offset=0").await;
    assert_eq!(page["project_id"], "ghp_fixture");
    assert_eq!(page["journal_healthy"], true);
    f.mutate(
        reqwest::Method::POST,
        "/analysis/jobs/ffbb8855-aefa-45c1-8c4b-5ba304c4d93b/cancel",
        json!({}),
        StatusCode::OK,
    )
    .await;
}
