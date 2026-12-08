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
/// A disposable loopback PostgreSQL instance for the real Server Hand.
/// This test never consumes a production database URL, password or schema.
struct DisposableServerPg {
    root: tempfile::TempDir,
    bin: PathBuf,
    port: u16,
}
impl DisposableServerPg {
    fn start() -> Self {
        let bin = std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
            .map(PathBuf::from)
            .or_else(|_| {
                let output = Command::new("pg_config").arg("--bindir").output()?;
                if !output.status.success() {
                    return Err(std::io::Error::other("pg_config unavailable"));
                }
                Ok(PathBuf::from(
                    String::from_utf8_lossy(&output.stdout).trim(),
                ))
            })
            .expect("disposable PostgreSQL binaries required");
        assert!(
            bin.is_absolute()
                && bin.join("initdb").is_file()
                && bin.join("pg_ctl").is_file()
                && bin.join("psql").is_file(),
            "a disposable PostgreSQL toolchain is required"
        );
        let root = tempfile::Builder::new()
            .prefix("briareus-gateway-server-owner-")
            .tempdir_in("/tmp")
            .unwrap();
        let data = root.path().join("data");
        let socket = root.path().join("socket");
        fs::create_dir(&socket).unwrap();
        let port = local_port();
        let init = Command::new(bin.join("initdb"))
            .args([
                "--no-instructions",
                "--auth-local=trust",
                "--auth-host=trust",
                "-U",
                "postgres",
                "-D",
            ])
            .arg(&data)
            .output()
            .expect("disposable initdb executable");
        assert!(
            init.status.success(),
            "disposable initdb failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        let start = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .arg("-o")
            .arg(format!(
                "-c listen_addresses=127.0.0.1 -c unix_socket_directories={} -p {port}",
                socket.display()
            ))
            .arg("-l")
            .arg(root.path().join("postgres.log"))
            .args(["-w", "start"])
            .output()
            .expect("disposable PostgreSQL launcher");
        assert!(
            start.status.success(),
            "disposable PostgreSQL failed: {}",
            String::from_utf8_lossy(&start.stderr)
        );
        let fixture = Self { root, bin, port };
        fixture.psql([
            "-c",
            "CREATE TABLE public.runtime_settings (id INTEGER PRIMARY KEY, terminal_max_concurrent_processes INTEGER NOT NULL, terminal_max_exec_timeout_seconds INTEGER NOT NULL, terminal_max_job_runtime_seconds INTEGER NOT NULL); INSERT INTO public.runtime_settings VALUES (1, 1, 10, 30)",
        ]);
        let migration =
            self::root().join("services/hands/server/migrations/0001_owner_terminal_policy.sql");
        assert!(
            migration.is_file(),
            "Server owner policy migration required"
        );
        fixture.psql(["-f", migration.to_str().expect("UTF-8 repository path")]);
        fixture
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
        let log = home
            .path()
            .join(if gitlab { "gitlab.log" } else { "server.log" });
        let binary = if gitlab {
            binary(
                "BRIAREUS_TEST_GITLAB_BINARY",
                "services/hands/svc/gitlab/target/debug/briareus-gitlab",
            )
        } else {
            binary(
                "BRIAREUS_TEST_SERVER_BINARY",
                "services/hands/server/target/debug/briareus-server",
            )
        };
        let output = fs::File::create(&log).unwrap();
        let mut command = Command::new(binary);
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
            .env("SERVER_MOUNT_PATH", home.path().join("workspace"))
            .stdout(Stdio::from(output.try_clone().unwrap()))
            .stderr(Stdio::from(output));
        if gitlab {
            command.arg("--local");
        } else {
            command
                .env("TERMINAL_HOME", home.path().join("home"))
                .env("TERMINAL_CACHE_ROOT", home.path().join("cache"))
                .env("DEPLOYMENT_ENVIRONMENT", "fixture");
        }
        if let Some(pg) = &postgres {
            pg.set_env(&mut command);
        }
        let child = command.spawn().expect("start local-only real Hand");
        let origin = format!("http://127.0.0.1:{port}");
        let mut fixture = Self {
            child,
            _home: home,
            _postgres: postgres,
            log,
            origin,
        };
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let start = Instant::now();
        loop {
            assert!(
                fixture.child.try_wait().unwrap().is_none(),
                "Native Hand exited before ready: {}",
                fs::read_to_string(&fixture.log).unwrap_or_default()
            );
            if let Ok(reply) = http.get(format!("{}/health", fixture.origin)).send().await
                && reply.status().is_success()
            {
                return fixture;
            }
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "Hand did not start: {}",
                fs::read_to_string(&fixture.log).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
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
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":protocol,"capabilities":{},
            "clientInfo":{"name":"gateway-native-real-hands","version":"1"}
        }});
        let result = context.dispatch(Method::POST, init).await;
        let negotiated = result["result"]["protocolVersion"]
            .as_str()
            .expect("MCP Hand must negotiate a protocol revision");
        assert!(
            ["2025-03-26", "2025-11-25", "2026-07-28"].contains(&negotiated),
            "unsupported native MCP protocol revision: {negotiated}"
        );
        context.protocol = negotiated.to_string();
        context.id = 2;
        let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        let response = context
            .gateway
            .handle(
                context.service.clone(),
                context.url.clone(),
                &context.owner,
                request(
                    Method::POST,
                    context.session.as_deref(),
                    &context.protocol,
                    ready,
                ),
            )
            .await;
        assert!(
            response.status().is_success(),
            "MCP initialized notification: {}",
            response.status()
        );
        let _ = to_bytes(response.into_body(), 65536).await.unwrap();
        context
    }
    async fn dispatch(&mut self, method: Method, call: Value) -> Value {
        let response = self
            .gateway
            .handle(
                self.service.clone(),
                self.url.clone(),
                &self.owner,
                request(method, self.session.as_deref(), &self.protocol, call),
            )
            .await;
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
    let (proxy, _journal) = gateway();
    let server_identity = ServiceIdentity::new("server", "Server", "infrastructure").unwrap();
    let gitlab_identity = ServiceIdentity::new("gitlab", "GitLab", "svc").unwrap();

    let mut native = Session::open(
        &proxy,
        server_identity.clone(),
        format!("{}/mcp", server.origin),
        "2025-03-26",
    )
    .await;
    let server_tools = native.call("tools/list", json!({})).await;
    let server_tools = server_tools["result"]["tools"]
        .as_array()
        .expect("Server tool catalog");
    assert_eq!(server_tools.len(), 29);
    assert!(
        server_tools
            .iter()
            .any(|tool| tool["name"] == "terminal_exec")
    );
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

    let job = native.tool("job_start",json!({
        "workspace_id":"relay","command":"stty -echo; printf READY; read -r line; printf 'AFTER:%s' \"$line\"",
        "interactive":true
    })).await;
    let job_id = job["structuredContent"]["job_id"]
        .as_str()
        .expect("native job ID")
        .to_string();
    let first = native
        .tool("job_read", json!({"job_id":job_id,"wait_seconds":5}))
        .await;
    assert_eq!(first["structuredContent"]["output"], "READY");
    assert_eq!(first["structuredContent"]["state"], "running");
    let cursor = first["structuredContent"]["next_cursor"].as_u64().unwrap();

    // No browser, Panel, managed runtime, or prior Gateway session remains.
    drop(native);
    drop(proxy);
    let (restarted, _journal2) = gateway();
    let mut second = Session::open(
        &restarted,
        server_identity,
        format!("{}/mcp", server.origin),
        "2025-03-26",
    )
    .await;
    let status = second.tool("job_status", json!({"job_id":job_id})).await;
    assert_eq!(status["structuredContent"]["state"], "running");
    assert_eq!(status["structuredContent"]["output_bytes"], cursor);
    second
        .tool("job_write", json!({"job_id":job_id,"data":"reconnected\n"}))
        .await;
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
    second
        .tool("workspace_delete", json!({"workspace_id":"relay"}))
        .await;

    let mut gitlab_relay = Session::open(
        &restarted,
        gitlab_identity,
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
    let url = format!("{origin}/mcp");
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap();
    let init = http
        .post(&url)
        .header("accept", "application/json, text/event-stream")
        .json(
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2026-07-28","capabilities":{},
                "clientInfo":{"name":"gateway-native-real-hands","version":"1"}
            }}),
        )
        .send()
        .await
        .unwrap();
    assert!(init.status().is_success());
    let session = init
        .headers()
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = frame(&init.bytes().await.unwrap());
    let negotiated = body["result"]["protocolVersion"]
        .as_str()
        .expect("direct MCP negotiated protocol");
    assert_eq!(
        relayed.protocol, negotiated,
        "Gateway must preserve actual negotiated Hand protocol"
    );
    let mut initialized = http
        .post(&url)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", negotiated);
    if let Some(session) = session.as_deref() {
        initialized = initialized.header(SESSION_HEADER, session);
    }
    let ready = initialized
        .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .send()
        .await
        .unwrap();
    assert!(ready.status().is_success());

    for (id, method, params) in [
        (2, "tools/list", json!({})),
        (
            3,
            "tools/call",
            json!({"name":"read_project_workflow","arguments":{}}),
        ),
    ] {
        let mut request = http
            .post(&url)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", negotiated);
        if let Some(session) = session.as_deref() {
            request = request.header(SESSION_HEADER, session);
        }
        let response = request
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params.clone()}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "direct {method} HTTP {}",
            response.status()
        );
        let expected = frame(&response.bytes().await.unwrap());
        let actual = relayed.call(method, params).await;
        assert_eq!(
            actual, expected,
            "real GitLab {method} must retain tool catalogs, output and structuredContent exactly"
        );
    }
}
