//! Offline native HTTP MCP acceptance of the actual Server binary.
//! Uses isolated workspace, synthetic private Valkey/OTLP endpoints,
//! and no production credentials, volumes, services or outbound network.
#![cfg(unix)]

use axum::{
    Router,
    body::Bytes,
    extract::{OriginalUri, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::TcpListener as StdListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::sleep,
};

const TOKEN: &str = "fixture-token";
const OTEL_TOKEN: &str = "fixture-otel-token";
fn policy(timeout: u64) -> Value {
    json!({
        "max_concurrent_processes":1,
        "max_exec_timeout_seconds":timeout,
        "max_job_runtime_seconds":30
    })
}
struct FixtureState {
    values: BTreeMap<String, String>,
    reads: Vec<String>,
    unexpected_http: usize,
    otlp: BTreeMap<String, Vec<Vec<u8>>>,
}
impl FixtureState {
    fn new() -> Self {
        let values = BTreeMap::new();
        Self {
            values,
            reads: Vec::new(),
            unexpected_http: 0,
            otlp: BTreeMap::new(),
        }
    }
}
#[path = "native_wire/fixtures.rs"]
mod fixtures;
use fixtures::{TelemetryServer, ValkeyServer};
#[path = "native_wire/contract.rs"]
mod contract;
use contract::{assert_no_panel_policy_reads, exercise_resources, exercise_tools, inspect_catalog};
#[path = "native_wire/telemetry.rs"]
mod telemetry;
use telemetry::check_telemetry;
#[path = "support/postgres.rs"]
pub mod owner_pg;
use owner_pg::TestPostgres;
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn unused_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn mcp_json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .find_map(|data| serde_json::from_str::<Value>(data).ok())
            .expect("MCP JSON/SSE frame")
    })
}
struct McpClient {
    http: reqwest::Client,
    url: String,
    session: Option<String>,
    id: u32,
}
impl McpClient {
    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap()
    }

    fn initialization_payload() -> Value {
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-03-26","capabilities":{},
            "clientInfo":{"name":"native-server-wire","version":"1"}
        }})
    }

    fn session_id(response: &reqwest::Response) -> Option<String> {
        response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }

    async fn initialize(http: &reqwest::Client, url: &str) -> Option<String> {
        let response = http
            .post(url)
            .header("Accept", "application/json, text/event-stream")
            .json(&Self::initialization_payload())
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "MCP init HTTP {}",
            response.status()
        );
        let session = Self::session_id(&response);
        let frame = mcp_json(&response.text().await.unwrap());
        assert_eq!(frame["result"]["serverInfo"]["version"], "git-a1b2c3d4e5f6");
        session
    }

    fn session_request(&self) -> reqwest::RequestBuilder {
        let request = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream");
        match self.session.as_deref() {
            Some(session) => request.header("Mcp-Session-Id", session),
            None => request,
        }
    }

    async fn connect(url: String) -> Self {
        let http = Self::client();
        let session = Self::initialize(&http, &url).await;
        Self {
            http,
            url,
            session,
            id: 2,
        }
    }
    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.id;
        self.id += 1;
        let result = self
            .session_request()
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap();
        assert!(
            result.status().is_success(),
            "{method}: HTTP {}",
            result.status()
        );
        let frame = mcp_json(&result.text().await.unwrap());
        assert_eq!(frame["id"], id, "{method}: {frame}");
        frame
    }
    async fn tool(&mut self, name: &str, args: Value, expect_error: bool) -> Value {
        let response = self
            .request("tools/call", json!({"name":name,"arguments":args}))
            .await;
        assert_eq!(
            response["result"]["isError"], expect_error,
            "{name}: {response}"
        );
        response["result"]["structuredContent"].clone()
    }
}

struct WireHarness {
    shared: Arc<Mutex<FixtureState>>,
    _collector: TelemetryServer,
    cache: ValkeyServer,
    _postgres: TestPostgres,
    _isolated: tempfile::TempDir,
    process: Process,
    url: String,
    http: reqwest::Client,
    log_file: PathBuf,
}

impl WireHarness {
    fn command_environment(command: &mut Command, isolated: &Path, port: u16) {
        command
            .env_clear()
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
            )
            .env("SERVER_MOUNT_PATH", isolated.join("workspace"))
            .env("TERMINAL_HOME", isolated.join("home"))
            .env("TERMINAL_CACHE_ROOT", isolated.join("cache"))
            .env("BRIAREUS_SERVICE_TOKEN", TOKEN)
            .env("DEPLOYMENT_ENVIRONMENT", "fixture")
            .env("BIND_HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("TERMINAL_AUTO_CLEANUP_ENABLED", "false");
    }

    fn command_integrations(
        command: &mut Command,
        cache: &ValkeyServer,
        collector: &TelemetryServer,
    ) {
        command
            .env("RUST_MCP_DISCOVERY_ENABLED", "true")
            .env("VALKEY_URL", format!("redis://127.0.0.1:{}/0", cache.port))
            .env("VALKEY_USERNAME", "default")
            .env("VALKEY_PASSWORD", TOKEN)
            .env("OTEL_ENDPOINT", &collector.url)
            .env("OTEL_BEARER_TOKEN", OTEL_TOKEN)
            .env("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000")
            .env("SOURCE_COMMIT", "A1B2C3D4E5F6A7B8");
    }

    fn http_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap()
    }

    fn assert_discovery_inventory(&self) {
        let state = self.shared.lock().unwrap();
        let inventory = state
            .values
            .get("briareus:v1:services:fixture:inventory:server")
            .expect("Server discovery inventory");
        assert_eq!(
            serde_json::from_str::<Value>(inventory).unwrap(),
            json!({"id":"server","name":"Server","group":"infrastructure"})
        );
        assert!(
            state
                .values
                .keys()
                .any(|key| key.contains(":lease:server:"))
        );
    }

    fn panel_manifest() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../control-panel/api/Cargo.toml")
    }

    fn consumer_command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("cargo");
        command
            .args(["test", "--locked", "--manifest-path"])
            .arg(Self::panel_manifest())
            .args([
                "--lib",
                "acceptance::server_panel_wire",
                "--",
                "--ignored",
                "--exact",
            ])
            .env("BRIAREUS_TEST_SERVER_FIXTURE_ORIGIN", &self.url)
            .env(
                "BRIAREUS_TEST_SERVER_FIXTURE_CACHE_PORT",
                self.cache.port.to_string(),
            );
        command
    }

    fn server_command(
        isolated: &Path,
        port: u16,
        cache: &ValkeyServer,
        panel: &TelemetryServer,
        postgres: &TestPostgres,
    ) -> Command {
        let out = fs::File::create(isolated.join("server.log")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-server"));
        Self::command_environment(&mut command, isolated, port);
        Self::command_integrations(&mut command, cache, panel);
        command
            .stdout(Stdio::from(out.try_clone().unwrap()))
            .stderr(Stdio::from(out));
        postgres.set_env(&mut command);
        command
    }

    async fn fixtures(
        shared: &Arc<Mutex<FixtureState>>,
    ) -> (TelemetryServer, ValkeyServer, TestPostgres) {
        let panel = TelemetryServer::start(Arc::clone(shared)).await;
        let cache = ValkeyServer::start(Arc::clone(shared)).await;
        let postgres = TestPostgres::start().await;
        (panel, cache, postgres)
    }

    async fn launch(
        isolated: &tempfile::TempDir,
        panel: &TelemetryServer,
        cache: &ValkeyServer,
        postgres: &TestPostgres,
    ) -> (Process, String, reqwest::Client, PathBuf) {
        let port = unused_port();
        let log_file = isolated.path().join("server.log");
        let mut command = Self::server_command(isolated.path(), port, cache, panel, postgres);
        let mut process = Process(command.spawn().unwrap());
        let url = format!("http://127.0.0.1:{port}");
        let http = Self::http_client();
        Self::await_readiness(&mut process, &http, &url, &log_file).await;
        (process, url, http, log_file)
    }

    fn assert_alive(process: &mut Process, log: &Path) {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "Server exited before readiness: {}",
            fs::read_to_string(log).unwrap_or_default()
        );
    }

    async fn start() -> Self {
        let shared = Arc::new(Mutex::new(FixtureState::new()));
        let (panel, cache, postgres) = Self::fixtures(&shared).await;
        let isolated = tempfile::tempdir().unwrap();
        let (process, url, http, log_file) =
            Self::launch(&isolated, &panel, &cache, &postgres).await;
        Self {
            shared,
            _collector: panel,
            cache,
            _postgres: postgres,
            _isolated: isolated,
            process,
            url,
            http,
            log_file,
        }
    }

    async fn await_readiness(process: &mut Process, http: &reqwest::Client, url: &str, log: &Path) {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            Self::assert_alive(process, log);
            if let Ok(response) = http.get(format!("{url}/health")).send().await
                && response.status().is_success()
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Server readiness timed out: {}",
                fs::read_to_string(log).unwrap_or_default()
            );
            sleep(Duration::from_millis(60)).await;
        }
    }

    async fn check_discovery(&self) {
        let discovery: Value = self
            .http
            .get(format!("{}/health/discovery", self.url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(discovery["ready"], true);
        self.assert_discovery_inventory();
    }

    async fn verify_panel_consumer(&self) {
        // Real administrative client runs against the disposable Server.
        let output = self.consumer_command().output().await.unwrap();
        assert!(
            output.status.success(),
            "native Panel consumer acceptance failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("test acceptance::server_panel_wire ... ok"),
            "Panel consumer test did not execute: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    async fn wait_shutdown(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.process.0.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "Server failed graceful shutdown: {}",
                fs::read_to_string(&self.log_file).unwrap_or_default()
            );
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn shutdown(&mut self) {
        // SAFETY: this PID belongs to the synthetic subprocess created above.
        assert_eq!(
            unsafe { libc::kill(self.process.0.id() as i32, libc::SIGTERM) },
            0
        );
        let status = self.wait_shutdown().await;
        assert!(
            status.success(),
            "Server graceful shutdown: {}",
            fs::read_to_string(&self.log_file).unwrap_or_default()
        );
    }

    fn assert_owner_isolation(&self) {
        assert_no_panel_policy_reads(&self.shared);
        let state = self.shared.lock().unwrap();
        assert!(
            !state
                .values
                .keys()
                .any(|key| key.contains(":lease:server:")),
            "Server lease not withdrawn",
        );
    }

    async fn exercise_contract(&mut self) {
        self.check_discovery().await;
        let mut client = McpClient::connect(format!("{}/mcp", self.url)).await;
        let catalog = inspect_catalog(&mut client).await;
        let called = exercise_tools(&mut client, &self.shared, &self.url).await;
        assert_eq!(
            called, catalog,
            "every captured Server MCP tool must be invoked"
        );
        exercise_resources(&mut client).await;
        let fallback = McpClient::connect(format!("{}/mcp", self.url)).await;
        drop(fallback);
        self.shutdown().await;
        self.assert_owner_isolation();
        check_telemetry(&self.shared).await;
    }
}

#[tokio::test]
async fn full_server_mcp_wire_policy_jobs_skills_audit_and_otel() {
    let mut fixture = WireHarness::start().await;
    fixture.exercise_contract().await;
}

#[tokio::test]
#[ignore = "requires building and exercising the independent Control Panel API"]
async fn server_control_panel_admin_integration() {
    let mut fixture = WireHarness::start().await;
    fixture.check_discovery().await;
    fixture.verify_panel_consumer().await;
    fixture.shutdown().await;
    fixture.assert_owner_isolation();
}
