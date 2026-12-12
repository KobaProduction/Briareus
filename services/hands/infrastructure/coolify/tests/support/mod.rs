//! Isolated synthetic providers and a real private MCP binary. No live credentials.
mod postgres;
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use briareus_provider_accounts::{
    AccountMutation, AccountPublic, ImportAccount, ProviderAccountStore, ProviderHand,
};
use postgres::FixturePostgres;
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener as AsyncListener, task::JoinHandle, time::sleep};
use zeroize::Zeroizing;

pub const PANEL_TOKEN: &str = "synthetic-panel-token";
pub const ACCOUNT_ID: &str = "00000000-0000-4000-8000-000000000001";
pub const PROVIDER_TOKEN: &str = "synthetic-provider-token";
pub const LOCAL_VALUE: &str = "synthetic-local-value";
pub fn variables() -> Value {
    json!([
        {"key":"LOCAL","value":LOCAL_VALUE,"is_shared":false},
        {"key":"LOCKED","real_value":"synthetic-locked-value","is_locked":true},
        {"key":"SHARED","value":"synthetic-shared-value","is_shared":true},
        {"key":"REFERENCE","value":"{{project.X}}","real_value":"synthetic-reference-value"},
        {"key":"REDACTED","value":"********"},
        {"key":"SHORT","value":"abcd"},
        {"key":"EMPTY","value":""}
    ])
}

pub struct FixtureState {
    pub requests: Vec<(bool, Method, String)>,
    pub audit: Vec<Value>,
    pub status: u16,
    pub revision: &'static str,
    pub enabled: bool,
    pub env_rows: Value,
    pub deployment_list_override: Option<Value>,
    pub application_deployments_override: Option<Value>,
}
impl Default for FixtureState {
    fn default() -> Self {
        Self {
            requests: vec![],
            audit: vec![],
            status: 200,
            revision: "r1",
            enabled: true,
            env_rows: variables(),
            deployment_list_override: None,
            application_deployments_override: None,
        }
    }
}
#[derive(Clone)]
struct Provider {
    shared: Arc<Mutex<FixtureState>>,
    panel: bool,
    provider_url: String,
}

fn json_response(status: u16, payload: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(payload)).into_response()
}
fn panel_response(
    p: &Provider,
    state: &mut FixtureState,
    method: &Method,
    path: &str,
    body: Bytes,
) -> Response {
    let account = json!({
        "id":ACCOUNT_ID,"alias":"fixture","provider":"coolify","auth_type":"coolify_api_token",
        "credential":PROVIDER_TOKEN,"base_url":p.provider_url,"enabled":state.enabled,
        "verify_tls":true,"ca_cert_pem":null,"created_at":"created","updated_at":state.revision,"external_id":null
    });
    match (method, path) {
        (&Method::GET, "/internal/accounts") => {
            json_response(200, json!({"accounts":[account],"count":1}))
        }
        (&Method::GET, "/internal/accounts/00000000-0000-4000-8000-000000000001/resolve") => {
            json_response(200, account)
        }
        (&Method::POST, "/internal/events/batch") => {
            state.audit.push(serde_json::from_slice(&body).unwrap());
            StatusCode::NO_CONTENT.into_response()
        }
        _ => json_response(404, json!({})),
    }
}
fn simulated_deployment_logs() -> Value {
    json!({"status":"finished","deployment_uuid":"d","logs":[{
        "timestamp":"now","type":"stdout",
        "output":format!("API_TOKEN=\"secret with spaces\"\nAuthorization: Bearer synthetic-log-key\n{PROVIDER_TOKEN}\nошибка 🚀"),
        "command":"omit-me"
    }]})
}

fn metadata_payload(path: &str) -> Option<Value> {
    match path {
        "/api/v1/services/svc" => Some(json!({"name":"service","docker_compose":"omit-me",
                "applications":[{"name":"web","secret":"omit-me"}],
                "databases":[{"name":"db","password":"omit-me"}]})),
        "/api/v1/servers"
        | "/api/v1/servers/s/resources"
        | "/api/v1/applications"
        | "/api/v1/services"
        | "/api/v1/deployments" => {
            Some(json!([{"uuid":"id","name":"fixture","status":"healthy","secret":"omit-me"}]))
        }
        "/api/v1/teams/current" | "/api/v1/applications/app" => {
            Some(json!({"uuid":"app","name":"fixture","secret":"omit-me"}))
        }
        _ => None,
    }
}

fn read_payload(state: &FixtureState, path: &str) -> Option<Value> {
    if path.ends_with("/envs") {
        return Some(state.env_rows.clone());
    }
    if path.ends_with("/storages") {
        return Some(json!({"persistent_storages":[{
            "name":"data","mount_path":"/data","host_path":"omit-me"}],
            "file_storages":[{"name":"cfg","content":"omit-me"}]}));
    }
    if path.ends_with("/logs")
        || (path.starts_with("/api/v1/deployments/")
            && !path.starts_with("/api/v1/deployments/applications/"))
    {
        return Some(simulated_deployment_logs());
    }
    if path.starts_with("/api/v1/deployments/applications/") {
        return Some(json!({"deployments":[{"status":"finished","secret":"omit-me"}]}));
    }
    metadata_payload(path)
}

fn simulated_mutation(uri: &Uri) -> Option<Value> {
    let path = uri.path();
    if path == "/api/v1/deploy" {
        let url = reqwest::Url::parse(&format!("http://localhost{uri}")).unwrap();
        let uuid = url.query_pairs().find(|(key, _)| key == "uuid")?.1;
        return Some(json!({"deployments":[{
            "resource_uuid":uuid,"deployment_uuid":"d","secret":"omit-me"}]}));
    }
    if path.ends_with("/restart") {
        return Some(json!({"message":"queued","deployment_uuid":"d","secret":"omit-me"}));
    }
    None
}

fn read_override(state: &FixtureState, path: &str) -> Option<Value> {
    if path == "/api/v1/deployments" {
        return state.deployment_list_override.clone();
    }
    if path.starts_with("/api/v1/deployments/applications/") {
        return state.application_deployments_override.clone();
    }
    None
}

fn provider_payload(state: &FixtureState, method: &Method, uri: &Uri) -> Option<Value> {
    match *method {
        Method::POST => simulated_mutation(uri),
        Method::GET => read_override(state, uri.path()).or_else(|| read_payload(state, uri.path())),
        _ => None,
    }
}
fn authorized_fixture_request(provider: &Provider, headers: &HeaderMap) -> bool {
    let token = if provider.panel {
        PANEL_TOKEN
    } else {
        PROVIDER_TOKEN
    };
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        == Some(&format!("Bearer {token}"))
}

fn provider_reply(state: &FixtureState, method: &Method, uri: &Uri) -> Response {
    if state.status != 200 {
        return json_response(state.status, json!({"secret":"synthetic-error-body"}));
    }
    match provider_payload(state, method, uri) {
        Some(body) => json_response(200, body),
        None => json_response(404, json!({})),
    }
}

async fn route(
    State(p): State<Provider>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorized_fixture_request(&p, &headers) {
        return json_response(401, json!({}));
    }
    let mut state = p.shared.lock().unwrap();
    state
        .requests
        .push((p.panel, method.clone(), uri.to_string()));
    if p.panel {
        return panel_response(&p, &mut state, &method, uri.path(), body);
    }
    provider_reply(&state, &method, &uri)
}

async fn serve(p: Provider) -> (String, JoinHandle<()>) {
    let listener = AsyncListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(route).with_state(p))
            .await
            .unwrap();
    });
    (format!("http://{address}"), task)
}

pub struct Fixture {
    pub state: Arc<Mutex<FixtureState>>,
    pub url: String,
    child: Child,
    owner: ProviderAccountStore,
    _database: sqlx::PgPool,
    _postgres: FixturePostgres,
    servers: [JoinHandle<()>; 2],
}
async fn fixture_providers(shared: &Arc<Mutex<FixtureState>>) -> (String, [JoinHandle<()>; 2]) {
    let (url, provider) = serve(Provider {
        shared: Arc::clone(shared),
        panel: false,
        provider_url: String::new(),
    })
    .await;
    let (_panel_url, panel) = serve(Provider {
        shared: Arc::clone(shared),
        panel: true,
        provider_url: url.clone(),
    })
    .await;
    (url, [panel, provider])
}

fn fixture_account(provider_url: &str) -> AccountPublic {
    AccountPublic {
        id: ACCOUNT_ID.into(),
        alias: "fixture".into(),
        provider: "coolify".into(),
        auth_type: "coolify_api_token".into(),
        base_url: provider_url.to_owned(),
        external_id: None,
        verify_tls: true,
        ca_cert_pem: None,
        enabled: true,
        created_at: "2026-12-07T01:00:00Z".into(),
        updated_at: "2026-12-07T01:00:00Z".into(),
        commit_identity: None,
        revision: 1,
    }
}

async fn fixture_owner(
    database: &sqlx::PgPool,
    provider_url: &str,
    key: &str,
) -> ProviderAccountStore {
    ProviderAccountStore::prepare_empty(database, ProviderHand::Coolify)
        .await
        .unwrap();
    let owner = ProviderAccountStore::new(database.clone(), ProviderHand::Coolify, key)
        .await
        .unwrap();
    owner
        .stage(ImportAccount {
            public: fixture_account(provider_url),
            credential: Zeroizing::new(PROVIDER_TOKEN.into()),
        })
        .await
        .unwrap();
    let (count, digest) = owner.manifest().await.unwrap();
    owner.activate(count, &digest).await.unwrap();
    owner
}

fn fixture_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn fixture_binary() -> std::path::PathBuf {
    option_env!("CARGO_BIN_EXE_briareus-coolify")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(format!("briareus-coolify{}", std::env::consts::EXE_SUFFIX))
        })
}

fn fixture_environment(
    postgres: &FixturePostgres,
    key: &str,
    port: u16,
    otel_endpoint: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("BRIAREUS_ENCRYPTION_KEY", key.into()),
        ("POSTGRES_HOST", "127.0.0.1".into()),
        ("POSTGRES_PORT", postgres.port.to_string()),
        ("POSTGRES_DATABASE", "postgres".into()),
        ("POSTGRES_USERNAME", "postgres".into()),
        ("POSTGRES_PASSWORD", "synthetic-unused-no-live-token".into()),
        ("BRIAREUS_SERVICE_TOKEN", PANEL_TOKEN.into()),
        ("PORT", port.to_string()),
        ("BIND_HOST", "127.0.0.1".into()),
        ("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*".into()),
        ("RUST_MCP_DISCOVERY_ENABLED", "false".into()),
        ("OTEL_ENDPOINT", otel_endpoint.into()),
        ("DEPLOYMENT_ENVIRONMENT", "test".into()),
        ("SOURCE_COMMIT", "abcdef1234567890".into()),
    ]
}

fn fixture_process(postgres: &FixturePostgres, key: &str, port: u16, otel_endpoint: &str) -> Child {
    // All inherited configuration is discarded, including live provider credentials.
    Command::new(fixture_binary())
        .env_clear()
        .envs(fixture_environment(postgres, key, port, otel_endpoint))
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

async fn await_fixture_health(mut fixture: Fixture) -> Fixture {
    let client = http();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            fixture.child.try_wait().unwrap().is_none(),
            "native binary exited"
        );
        if client
            .get(format!("{}/health", fixture.url))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            return fixture;
        }
        assert!(Instant::now() < deadline, "native Coolify failed to start");
        sleep(Duration::from_millis(50)).await;
    }
}

impl Fixture {
    pub async fn start() -> Self {
        Self::start_with_otel("").await
    }

    pub async fn start_with_otel(otel_endpoint: &str) -> Self {
        let state = Arc::new(Mutex::new(FixtureState::default()));
        let (provider_url, servers) = fixture_providers(&state).await;
        let postgres = FixturePostgres::start();
        let database = postgres.pool().await;
        let owner_key = fernet::Fernet::generate_key();
        let owner = fixture_owner(&database, &provider_url, &owner_key).await;
        let port = fixture_port();
        let child = fixture_process(&postgres, &owner_key, port, otel_endpoint);
        await_fixture_health(Self {
            state,
            url: format!("http://127.0.0.1:{port}"),
            child,
            owner,
            _database: database,
            _postgres: postgres,
            servers,
        })
        .await
    }
    pub fn provider_count(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(panel, _, _)| !*panel)
            .count()
    }
    async fn persist_revision_change(&self, previous: &str, next: &str) {
        if previous != next && next == "r2" {
            let original = self.owner.resolve(ACCOUNT_ID).await.unwrap().public;
            let mut updated = original.clone();
            updated.revision += 1;
            self.owner
                .upsert(AccountMutation {
                    public: updated,
                    expected_revision: Some(original.revision),
                    credential: None,
                })
                .await
                .unwrap();
        }
    }

    async fn persist_revocation(&self, should_revoke: bool) {
        if should_revoke {
            let original = self.owner.resolve(ACCOUNT_ID).await.unwrap().public;
            self.owner
                .revoke(ACCOUNT_ID, original.revision)
                .await
                .unwrap();
        }
    }

    pub async fn update(&self, change: impl FnOnce(&mut FixtureState)) {
        let (was_enabled, enabled, previous_revision, next_revision) = {
            let mut state = self.state.lock().unwrap();
            let was_enabled = state.enabled;
            let previous_revision = state.revision;
            change(&mut state);
            (
                was_enabled,
                state.enabled,
                previous_revision,
                state.revision,
            )
        };
        // Exercise durable owner state, not synthetic Panel authorization.
        self.persist_revision_change(previous_revision, next_revision)
            .await;
        self.persist_revocation(was_enabled && !enabled).await;
    }
    pub fn panel_count(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(panel, _, _)| *panel)
            .count()
    }
    fn audit_event_count(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .audit
            .iter()
            .map(|batch| batch["events"].as_array().map_or(0, Vec::len))
            .sum()
    }

    pub async fn audit(&self, minimum: usize) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let count = self.audit_event_count();
            if count >= minimum {
                return serde_json::to_string(&self.state.lock().unwrap().audit).unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "missing audit events: {count} < {minimum}"
            );
            sleep(Duration::from_millis(25)).await;
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for server in &self.servers {
            server.abort();
        }
    }
}
fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

pub struct Mcp {
    client: reqwest::Client,
    url: String,
    session: Option<String>,
    next_id: u64,
    pub info: Value,
}
impl Mcp {
    pub async fn connect(fixture: &Fixture) -> Self {
        let mut client = Self {
            client: http(),
            url: format!("{}/mcp", fixture.url),
            session: None,
            next_id: 1,
            info: Value::Null,
        };
        client.info=client.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{"extensions":{"io.modelcontextprotocol/skills":{}}},"clientInfo":{"name":"native-contract-test","version":"1"}})).await;
        let response = client
            .request(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        client
    }
    fn request(&self, body: Value) -> reqwest::RequestBuilder {
        let mut request = self
            .client
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&body);
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session);
        }
        request
    }
    fn response_message(body: &str, id: u64) -> Value {
        serde_json::from_str(body).unwrap_or_else(|_| {
            body.lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter_map(|data| serde_json::from_str::<Value>(data).ok())
                .find(|response| response["id"] == id)
                .expect("MCP response")
        })
    }

    async fn send_rpc(&self, method: &str, params: Value, id: u64) -> reqwest::Response {
        let response = self
            .request(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{method}: {}",
            response.status()
        );
        response
    }

    pub async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let response = self.send_rpc(method, params, id).await;
        if let Some(session) = response.headers().get("Mcp-Session-Id") {
            self.session = Some(session.to_str().unwrap().into());
        }
        let message = Self::response_message(&response.text().await.unwrap(), id);
        assert_eq!(message["id"], id);
        assert!(message.get("error").is_none(), "{method}: RPC error");
        message["result"].clone()
    }
    pub async fn call(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name":name,"arguments":args}))
            .await
    }
    pub async fn success(&mut self, name: &str, args: Value) -> Value {
        let result = self.call(name, args).await;
        assert_ne!(result["isError"], true, "{name}: tool failed");
        result
    }
    pub async fn denied(&mut self, name: &str, args: Value) -> String {
        let result = self.call(name, args).await;
        assert_eq!(result["isError"], true, "{name}: expected rejection");
        result["content"][0]["text"].as_str().unwrap().to_owned()
    }
}
