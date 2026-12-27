//! Explicit owner-wire acceptance with real native GitLab and Server binaries.
//! CI builds both Hand executables separately. No production identities or
//! network dependencies, and Gateway routes calls without Control Panel runtime.
//! These full-process tests are expensive and run explicitly in Gateway CI.
use super::*;
use axum::{body::to_bytes, http::HeaderValue};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpListener as StdListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repository root")
        .to_path_buf()
}
fn binary(variable: &str, relative: &str) -> PathBuf {
    let path = std::env::var_os(variable).map_or_else(|| root().join(relative), PathBuf::from);
    assert!(
        path.is_file(),
        "Build the native Hand executable before this contract: {}",
        path.display()
    );
    path
}
fn local_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn disposable_pg_bin() -> PathBuf {
    let bin = std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
        .map(PathBuf::from)
        .or_else(|_| pg_config_bin())
        .expect("disposable PostgreSQL binaries required");
    assert!(
        bin.is_absolute()
            && bin.join("initdb").is_file()
            && bin.join("pg_ctl").is_file()
            && bin.join("psql").is_file(),
        "a disposable PostgreSQL toolchain is required"
    );
    bin
}

fn pg_config_bin() -> std::io::Result<PathBuf> {
    let output = Command::new("pg_config").arg("--bindir").output()?;
    if !output.status.success() {
        return Err(std::io::Error::other("pg_config unavailable"));
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim(),
    ))
}

fn init_postgres(bin: &Path, data: &Path) {
    let init = Command::new(bin.join("initdb"))
        .args([
            "--no-instructions",
            "--auth-local=trust",
            "--auth-host=trust",
            "-U",
            "postgres",
            "-D",
        ])
        .arg(data)
        .output()
        .expect("disposable initdb executable");
    assert_pg_success(&init, "disposable initdb");
}

fn start_postgres(bin: &Path, root: &Path, data: &Path, socket: &Path, port: u16) {
    let start = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(data)
        .arg("-o")
        .arg(format!(
            "-c listen_addresses=127.0.0.1 -c unix_socket_directories={} -p {port}",
            socket.display()
        ))
        .arg("-l")
        .arg(root.join("postgres.log"))
        .args(["-w", "start"])
        .output()
        .expect("disposable PostgreSQL launcher");
    assert_pg_success(&start, "disposable PostgreSQL");
}

fn assert_pg_success(output: &std::process::Output, name: &str) {
    assert!(
        output.status.success(),
        "{name} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A disposable loopback PostgreSQL instance for the real Server Hand.
/// This test never consumes a production database URL, password or schema.
struct DisposableServerPg {
    root: tempfile::TempDir,
    bin: PathBuf,
    port: u16,
}
impl DisposableServerPg {
    fn start() -> Self {
        let bin = disposable_pg_bin();
        let root = tempfile::Builder::new()
            .prefix("briareus-gateway-server-owner-")
            .tempdir_in("/tmp")
            .unwrap();
        let data = root.path().join("data");
        let socket = root.path().join("socket");
        fs::create_dir(&socket).unwrap();
        let port = local_port();
        init_postgres(&bin, &data);
        start_postgres(&bin, root.path(), &data, &socket, port);
        let fixture = Self { root, bin, port };
        fixture.seed_policy();
        fixture
    }

    fn seed_policy(&self) {
        self.psql([
            "-c",
            "CREATE TABLE public.runtime_settings (id INTEGER PRIMARY KEY, terminal_max_concurrent_processes INTEGER NOT NULL, terminal_max_exec_timeout_seconds INTEGER NOT NULL, terminal_max_job_runtime_seconds INTEGER NOT NULL); INSERT INTO public.runtime_settings VALUES (1, 1, 10, 30)",
        ]);
        let migration =
            self::root().join("services/hands/server/migrations/0001_owner_terminal_policy.sql");
        assert!(
            migration.is_file(),
            "Server owner policy migration required"
        );
        self.psql(["-f", migration.to_str().expect("UTF-8 repository path")]);
    }

    fn psql<const N: usize>(&self, arguments: [&str; N]) {
        let output = Command::new(self.bin.join("psql"))
            .args(["-X", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1"])
            .arg("-p")
            .arg(self.port.to_string())
            .args(["-U", "postgres", "-d", "postgres"])
            .args(arguments)
            .output()
            .expect("disposable psql");
        assert!(
            output.status.success(),
            "disposable owner policy seed failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn set_env(&self, command: &mut Command) {
        command
            .env("POSTGRES_HOST", "127.0.0.1")
            .env("POSTGRES_PORT", self.port.to_string())
            .env("POSTGRES_USERNAME", "postgres")
            .env("POSTGRES_DATABASE", "postgres")
            .env("POSTGRES_PASSWORD", "synthetic-only-server-fixture");
    }
}
impl Drop for DisposableServerPg {
    fn drop(&mut self) {
        let stopped = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(self.root.path().join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .output()
            .is_ok_and(|r| r.status.success());
        if !stopped {
            let placeholder = tempfile::tempdir().unwrap();
            let retained = std::mem::replace(&mut self.root, placeholder).keep();
            eprintln!("Review disposable PostgreSQL before cleanup: {retained:?}");
        }
    }
}

struct FixtureProcess {
    child: Child,
    _home: tempfile::TempDir,
    _postgres: Option<DisposableServerPg>,
    log: PathBuf,
    origin: String,
}
impl Drop for FixtureProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl FixtureProcess {
    async fn start(gitlab: bool) -> Self {
        let port = local_port();
        let home = tempfile::tempdir().unwrap();
        let postgres = (!gitlab).then(DisposableServerPg::start);
        let log = home.path().join(hand_log_name(gitlab));
        let mut command = hand_command(gitlab, home.path(), &log, port);
        if let Some(pg) = &postgres {
            pg.set_env(&mut command);
        }
        let mut fixture = Self {
            child: command.spawn().expect("start local-only real Hand"),
            _home: home,
            _postgres: postgres,
            log,
            origin: format!("http://127.0.0.1:{port}"),
        };
        fixture.wait_ready().await;
        fixture
    }

    async fn wait_ready(&mut self) {
        let http = relay_client(Duration::from_secs(2));
        let start = Instant::now();
        loop {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "Native Hand exited before ready: {}",
                fs::read_to_string(&self.log).unwrap_or_default()
            );
            if hand_is_ready(&http, &self.origin).await {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "Hand did not start: {}",
                fs::read_to_string(&self.log).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn relay_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .unwrap()
}

async fn hand_is_ready(http: &reqwest::Client, origin: &str) -> bool {
    http.get(format!("{origin}/health"))
        .send()
        .await
        .is_ok_and(|reply| reply.status().is_success())
}

fn hand_log_name(gitlab: bool) -> &'static str {
    if gitlab { "gitlab.log" } else { "server.log" }
}

fn hand_binary(gitlab: bool) -> PathBuf {
    if gitlab {
        binary(
            "BRIAREUS_TEST_GITLAB_BINARY",
            "services/hands/svc/gitlab/target/debug/briareus-gitlab",
        )
    } else {
        binary(
            "BRIAREUS_TEST_SERVER_BINARY",
            "services/hands/server/target/debug/briareus-server",
        )
    }
}

fn hand_command(gitlab: bool, home: &Path, log: &Path, port: u16) -> Command {
    let output = fs::File::create(log).unwrap();
    let mut command = Command::new(hand_binary(gitlab));
    command
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
        )
        .env("BIND_HOST", "127.0.0.1")
        .env("PORT", port.to_string())
        .env("BRIAREUS_SERVICE_TOKEN", "fixture-private-token")
        .env("RUST_MCP_DISCOVERY_ENABLED", "false")
        .env("SERVER_MOUNT_PATH", home.join("workspace"))
        .stdout(Stdio::from(output.try_clone().unwrap()))
        .stderr(Stdio::from(output));
    set_hand_mode(&mut command, gitlab, home);
    command
}

fn set_hand_mode(command: &mut Command, gitlab: bool, home: &Path) {
    if gitlab {
        command.arg("--local");
    } else {
        command
            .env("TERMINAL_HOME", home.join("home"))
            .env("TERMINAL_CACHE_ROOT", home.join("cache"))
            .env("DEPLOYMENT_ENVIRONMENT", "fixture");
    }
}

fn principal() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "fixture-owner".into(),
        username: "fixture-owner".into(),
        display_name: "Fixture operator".into(),
        roles: vec!["tambov".into()],
        scopes: Vec::new(),
        client_id: "fixture-client".into(),
        expires_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 180,
    }
}
fn frame(raw: &[u8]) -> Value {
    if let Ok(decoded) = serde_json::from_slice(raw) {
        return decoded;
    }
    let source = std::str::from_utf8(raw).expect("UTF-8 MCP SSE event");
    source
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .find(|message| message.get("id").is_some())
        .unwrap_or_else(|| panic!("No MCP JSON-RPC frame in response: {source}"))
}
fn request(method: Method, session: Option<&str>, protocol: &str, data: Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri("/mcp")
        .header("host", "briareus.example")
        .header("origin", "https://briareus.example")
        .header("authorization", "Bearer non-forwardable")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", protocol);
    if let Some(session) = session {
        builder = builder.header(SESSION_HEADER, HeaderValue::from_str(session).unwrap());
    }
    builder.body(Body::from(data.to_string())).unwrap()
}
fn initialize_call(protocol: &str) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":protocol,"capabilities":{},
        "clientInfo":{"name":"gateway-native-real-hands","version":"1"}
    }})
}

struct Session<'a> {
    gateway: &'a McpGateway,
    service: ServiceIdentity,
    url: String,
    owner: VerifiedPrincipal,
    protocol: String,
    id: u64,
    session: Option<String>,
}
impl<'a> Session<'a> {
    async fn open(
        gateway: &'a McpGateway,
        service: ServiceIdentity,
        url: String,
        protocol: &str,
    ) -> Self {
        let mut context = Self {
            gateway,
            service,
            url,
            owner: principal(),
            protocol: protocol.into(),
            id: 1,
            session: None,
        };
        let result = context
            .dispatch(Method::POST, initialize_call(protocol))
            .await;
        context.accept_negotiated_protocol(&result);
        context.notify_ready().await;
        context
    }

    fn accept_negotiated_protocol(&mut self, result: &Value) {
        let negotiated = result["result"]["protocolVersion"]
            .as_str()
            .expect("MCP Hand must negotiate a protocol revision");
        assert!(
            ["2025-03-26", "2025-11-25", "2026-07-28"].contains(&negotiated),
            "unsupported native MCP protocol revision: {negotiated}"
        );
        self.protocol = negotiated.to_string();
        self.id = 2;
    }

    async fn notify_ready(&self) {
        let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        let response = self.forward(Method::POST, ready).await;
        assert!(
            response.status().is_success(),
            "MCP initialized notification: {}",
            response.status()
        );
        let _ = to_bytes(response.into_body(), 65536).await.unwrap();
    }

    async fn forward(&self, method: Method, call: Value) -> Response {
        self.gateway
            .handle(
                self.service.clone(),
                self.url.clone(),
                &self.owner,
                request(method, self.session.as_deref(), &self.protocol, call),
            )
            .await
    }

    async fn dispatch(&mut self, method: Method, call: Value) -> Value {
        let response = self.forward(method, call).await;
        assert!(
            response.status().is_success(),
            "MCP HTTP {} for {}",
            response.status(),
            self.service.id
        );
        if let Some(session) = response.headers().get(SESSION_HEADER) {
            self.session = Some(session.to_str().unwrap().to_string());
        }
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        frame(&body)
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.id;
        self.id += 1;
        let frame = self
            .dispatch(
                Method::POST,
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            )
            .await;
        assert_eq!(frame["id"], id, "MCP response pairing {method}: {frame}");
        frame
    }
    async fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self
            .call("tools/call", json!({"name":name,"arguments":arguments}))
            .await;
        assert_eq!(
            response["result"]["isError"], false,
            "native Hand tool {name}: {response}"
        );
        response["result"].clone()
    }
}
fn gateway() -> (McpGateway, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let instance = McpGateway::new(dir.path(), journal::MAX_BYTES).unwrap();
    (instance, dir)
}

// Deliberately opt-in: the dedicated Gateway workflow builds both independently
// deployed Rust Hands first, then executes this real binary-to-Gateway test.
// Ordinary `cargo test` and the aggregate gate remain portable when those
// separate owner executables have not yet been built.
#[tokio::test]
#[ignore = "requires prebuilt native Server and GitLab Hand executables"]
async fn real_server_and_gitlab_hands_preserve_native_tools_across_gateway_restart() {
    let server = FixtureProcess::start(false).await;
    let gitlab = FixtureProcess::start(true).await;
    let job = start_server_before_restart(&server).await;
    let (restarted, _journal) = gateway();
    assert_server_after_restart(&restarted, &server, &job).await;
    assert_gitlab_after_restart(&restarted, &gitlab).await;
}

struct RunningJob {
    id: String,
    cursor: u64,
}

async fn start_server_before_restart(server: &FixtureProcess) -> RunningJob {
    let (proxy, _journal) = gateway();
    let mut native = open_server_relay(&proxy, server).await;
    assert_server_catalog(&mut native, &server.origin).await;
    assert_workspace_command(&mut native).await;
    let job_id = start_interactive_job(&mut native).await;
    let cursor = assert_interactive_ready(&mut native, &job_id).await;
    // Leave the native job running, with no prior Gateway session or instance.
    drop(native);
    drop(proxy);
    RunningJob { id: job_id, cursor }
}

async fn open_server_relay<'a>(proxy: &'a McpGateway, server: &FixtureProcess) -> Session<'a> {
    Session::open(
        proxy,
        ServiceIdentity::new("server", "Server", "infrastructure").unwrap(),
        format!("{}/mcp", server.origin),
        "2025-03-26",
    )
    .await
}

async fn assert_server_catalog(native: &mut Session<'_>, origin: &str) {
    let direct = DirectHandSession::open(origin, &native.protocol).await;
    assert_eq!(native.protocol, direct.protocol);
    direct.notify_ready().await;
    let expected = direct.call(2, "tools/list", &json!({})).await;
    let actual = native.call("tools/list", json!({})).await;
    assert_eq!(actual, expected, "Server catalog changed in transit");
    let tools = actual["result"]["tools"]
        .as_array()
        .expect("Server tool catalog");
    for name in ["terminal_exec", "get_help"] {
        let count = tools.iter().filter(|tool| tool["name"] == name).count();
        assert_eq!(count, 1, "{name}");
    }
}

async fn assert_workspace_command(native: &mut Session<'_>) {
    let workspace = native
        .tool("workspace_create", json!({"workspace_id":"relay"}))
        .await;
    assert_eq!(workspace["structuredContent"]["created"], true);
    let output = native
        .tool(
            "terminal_exec",
            json!({"workspace_id":"relay","command":"printf server-relay-ok"}),
        )
        .await;
    assert_eq!(output["structuredContent"]["stdout"], "server-relay-ok");
    assert_eq!(output["structuredContent"]["exit_code"], 0);
}

async fn start_interactive_job(native: &mut Session<'_>) -> String {
    let job = native.tool("job_start",json!({
        "workspace_id":"relay","command":"stty -echo; printf READY; read -r line; printf 'AFTER:%s' \"$line\"",
        "interactive":true
    })).await;
    job["structuredContent"]["job_id"]
        .as_str()
        .expect("native job ID")
        .to_string()
}

async fn assert_interactive_ready(native: &mut Session<'_>, job_id: &str) -> u64 {
    let first = native
        .tool("job_read", json!({"job_id":job_id,"wait_seconds":5}))
        .await;
    assert_eq!(first["structuredContent"]["output"], "READY");
    assert_eq!(first["structuredContent"]["state"], "running");
    first["structuredContent"]["next_cursor"].as_u64().unwrap()
}

async fn assert_server_after_restart(
    proxy: &McpGateway,
    server: &FixtureProcess,
    job: &RunningJob,
) {
    let mut second = open_server_relay(proxy, server).await;
    resume_interactive_job(&mut second, &job.id, job.cursor).await;
    assert_interactive_result(&mut second, &job.id, job.cursor).await;
    second
        .tool("workspace_delete", json!({"workspace_id":"relay"}))
        .await;
}

async fn resume_interactive_job(second: &mut Session<'_>, job_id: &str, cursor: u64) {
    let status = second.tool("job_status", json!({"job_id":job_id})).await;
    assert_eq!(status["structuredContent"]["state"], "running");
    assert_eq!(status["structuredContent"]["output_bytes"], cursor);
    second
        .tool("job_write", json!({"job_id":job_id,"data":"reconnected\n"}))
        .await;
}

async fn assert_interactive_result(second: &mut Session<'_>, job_id: &str, cursor: u64) {
    let done = second
        .tool("job_wait", json!({"job_id":job_id,"timeout_seconds":5}))
        .await;
    assert_eq!(done["structuredContent"]["state"], "completed");
    assert_eq!(done["structuredContent"]["exit_code"], 0);
    let tail = second
        .tool("job_read", json!({"job_id":job_id,"cursor":cursor}))
        .await;
    assert_eq!(tail["structuredContent"]["output"], "AFTER:reconnected");
    assert_eq!(tail["structuredContent"]["eof"], true);
}

async fn assert_gitlab_after_restart(restarted: &McpGateway, gitlab: &FixtureProcess) {
    let mut gitlab_relay = Session::open(
        restarted,
        ServiceIdentity::new("gitlab", "GitLab", "svc").unwrap(),
        format!("{}/mcp", gitlab.origin),
        "2026-07-28",
    )
    .await;
    compare_native_gitlab_direct_and_relay(&mut gitlab_relay, &gitlab.origin).await;
}

// The actual native GitLab Hand, not a JSON mock, is the oracle for Gateway
// response equality. In particular both content and structuredContent must
// survive the relay with the selected MCP protocol revision unchanged.
async fn compare_native_gitlab_direct_and_relay(relayed: &mut Session<'_>, origin: &str) {
    let direct = DirectHandSession::open(origin, "2026-07-28").await;
    assert_eq!(
        relayed.protocol, direct.protocol,
        "Gateway must preserve actual negotiated Hand protocol"
    );
    direct.notify_ready().await;
    for (id, method, params) in gitlab_catalog_cases() {
        let expected = direct.call(id, method, &params).await;
        let actual = relayed.call(method, params).await;
        assert_eq!(
            actual, expected,
            "real GitLab {method} must retain tool catalogs, output and structuredContent exactly"
        );
    }
}

fn gitlab_catalog_cases() -> [(u64, &'static str, Value); 2] {
    [
        (2, "tools/list", json!({})),
        (
            3,
            "tools/call",
            json!({"name":"read_project_workflow","arguments":{}}),
        ),
    ]
}

struct DirectHandSession {
    http: reqwest::Client,
    url: String,
    protocol: String,
    session: Option<String>,
}

impl DirectHandSession {
    async fn open(origin: &str, protocol: &str) -> Self {
        let http = relay_client(Duration::from_secs(12));
        let url = format!("{origin}/mcp");
        let init = direct_initialize(&http, &url, protocol).await;
        let session = init
            .headers()
            .get(SESSION_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let protocol = negotiated_direct_protocol(init).await;
        Self {
            http,
            url,
            protocol,
            session,
        }
    }

    fn request(&self) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", &self.protocol);
        if let Some(session) = self.session.as_deref() {
            request = request.header(SESSION_HEADER, session);
        }
        request
    }

    async fn notify_ready(&self) {
        let ready = self
            .request()
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap();
        assert!(ready.status().is_success());
    }

    async fn call(&self, id: u64, method: &str, params: &Value) -> Value {
        let response = self
            .request()
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "direct {method} HTTP {}",
            response.status()
        );
        frame(&response.bytes().await.unwrap())
    }
}

async fn direct_initialize(http: &reqwest::Client, url: &str, protocol: &str) -> reqwest::Response {
    let init = http
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .json(&initialize_call(protocol))
        .send()
        .await
        .unwrap();
    assert!(init.status().is_success());
    init
}

async fn negotiated_direct_protocol(init: reqwest::Response) -> String {
    let body = frame(&init.bytes().await.unwrap());
    body["result"]["protocolVersion"]
        .as_str()
        .expect("direct MCP negotiated protocol")
        .to_string()
}
