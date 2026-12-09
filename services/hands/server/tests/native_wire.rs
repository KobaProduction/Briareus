//! Offline native HTTP MCP acceptance of the actual Server binary.
//! Uses isolated workspace, synthetic private Panel/Valkey/OTLP endpoints,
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
    path::PathBuf,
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
const CACHE_KEY: &str = "briareus:v1:system:runtime:terminal";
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
    policy_requests: usize,
    events: Vec<Value>,
    otlp: BTreeMap<String, Vec<Vec<u8>>>,
}
impl FixtureState {
    fn new() -> Self {
        let mut values = BTreeMap::new();
        values.insert(CACHE_KEY.into(), policy(10).to_string());
        Self {
            values,
            reads: Vec::new(),
            policy_requests: 0,
            events: Vec::new(),
            otlp: BTreeMap::new(),
        }
    }
}
fn resp_bulk(value: &str) -> Vec<u8> {
    format!("${}\r\n{value}\r\n", value.len()).into_bytes()
}
fn resp_array(values: &[String]) -> Vec<u8> {
    let mut result = format!("*{}\r\n", values.len()).into_bytes();
    for value in values {
        result.extend(resp_bulk(value));
    }
    result
}
async fn read_command(reader: &mut BufReader<TcpStream>) -> std::io::Result<Option<Vec<String>>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let count: usize = line
        .strip_prefix('*')
        .expect("RESP array header")
        .trim()
        .parse()
        .unwrap();
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        line.clear();
        reader.read_line(&mut line).await?;
        let len: usize = line
            .strip_prefix('$')
            .expect("RESP bulk header")
            .trim()
            .parse()
            .unwrap();
        let mut bytes = vec![0; len + 2];
        reader.read_exact(&mut bytes).await?;
        assert!(bytes.ends_with(b"\r\n"));
        bytes.truncate(len);
        args.push(String::from_utf8(bytes).unwrap());
    }
    Ok(Some(args))
}
struct ValkeyServer {
    port: u16,
    task: JoinHandle<()>,
}
impl Drop for ValkeyServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl ValkeyServer {
    async fn start(shared: Arc<Mutex<FixtureState>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let shared = Arc::clone(&shared);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(socket);
                    let mut authenticated = false;
                    while let Ok(Some(args)) = read_command(&mut reader).await {
                        let command = args.first().map(String::as_str).unwrap_or("");
                        let response = {
                            let mut state = shared.lock().unwrap();
                            match command {
                                "AUTH" if args == ["AUTH", "default", TOKEN] => {
                                    authenticated = true;
                                    b"+OK\r\n".to_vec()
                                }
                                _ if !authenticated => b"-NOAUTH\r\n".to_vec(),
                                "GET" if args.len() == 2 => {
                                    state.reads.push(args[1].clone());
                                    state
                                        .values
                                        .get(&args[1])
                                        .map_or_else(|| b"$-1\r\n".to_vec(), |v| resp_bulk(v))
                                }
                                "CLIENT" if args.get(1).map(String::as_str) == Some("SETINFO") => {
                                    b"+OK\r\n".to_vec()
                                }
                                "SET" if args.len() >= 3 => {
                                    assert!(
                                        args[1] == CACHE_KEY
                                            || args[1].starts_with("briareus:v1:services:fixture:"),
                                        "unexpected Valkey key {}",
                                        args[1]
                                    );
                                    if args[1].contains(":lease:") {
                                        assert_eq!(&args[3..], ["EX", "20"]);
                                    }
                                    if args[1] == CACHE_KEY {
                                        assert_eq!(&args[3..], ["EX", "30"]);
                                    }
                                    state.values.insert(args[1].clone(), args[2].clone());
                                    b"+OK\r\n".to_vec()
                                }
                                "DEL" if args.len() == 2 => {
                                    if state.values.remove(&args[1]).is_some() {
                                        b":1\r\n".to_vec()
                                    } else {
                                        b":0\r\n".to_vec()
                                    }
                                }
                                "SCAN" if args.len() >= 4 => {
                                    let pattern = &args[3];
                                    let prefix = pattern.trim_end_matches('*');
                                    let matching: Vec<String> = state
                                        .values
                                        .keys()
                                        .filter(|k| k.starts_with(prefix))
                                        .cloned()
                                        .collect();
                                    let mut reply = b"*2\r\n$1\r\n0\r\n".to_vec();
                                    reply.extend(resp_array(&matching));
                                    reply
                                }
                                _ => b"-ERR unexpected fixture command\r\n".to_vec(),
                            }
                        };
                        if reader.get_mut().write_all(&response).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        Self { port, task }
    }
}

#[derive(Clone)]
struct PanelState(Arc<Mutex<FixtureState>>);
async fn panel_handler(
    State(PanelState(shared)): State<PanelState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    if method == Method::POST && path.starts_with("/v1/") {
        assert_eq!(
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok()),
            Some("Bearer fixture-otel-token")
        );
        shared
            .lock()
            .unwrap()
            .otlp
            .entry(path.to_owned())
            .or_default()
            .push(body.to_vec());
        return StatusCode::OK.into_response();
    }
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok()),
        Some("Bearer fixture-token")
    );
    match (method, path) {
        (Method::GET, "/internal/runtime-settings/terminal") => {
            let mut state = shared.lock().unwrap();
            state.policy_requests += 1;
            state
                .values
                .insert(CACHE_KEY.into(), policy(10).to_string());
            (StatusCode::OK, axum::Json(policy(10))).into_response()
        }
        (Method::POST, "/internal/events/batch") => {
            let payload: Value = serde_json::from_slice(&body).unwrap();
            shared
                .lock()
                .unwrap()
                .events
                .extend(payload["events"].as_array().unwrap().iter().cloned());
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
struct PanelServer {
    url: String,
    task: JoinHandle<()>,
}
impl Drop for PanelServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl PanelServer {
    async fn start(shared: Arc<Mutex<FixtureState>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(panel_handler))
            .with_state(PanelState(shared));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, task }
    }
}
/// Disposable localhost PostgreSQL for owner-backed Server wire acceptance.
/// No production DSN, node password or existing data is ever used.
struct TestPostgres {
    root: tempfile::TempDir,
    bin: PathBuf,
    port: u16,
    _pool: sqlx::PgPool,
}
impl TestPostgres {
    async fn start() -> Self {
        let bin = std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
            .map(PathBuf::from)
            .or_else(|_| {
                let output = Command::new("pg_config").arg("--bindir").output()?;
                if !output.status.success() {
                    return Err(std::io::Error::other("pg_config --bindir failed"));
                }
                Ok(PathBuf::from(
                    String::from_utf8_lossy(&output.stdout).trim(),
                ))
            })
            .expect("disposable PostgreSQL binaries required (BRIAREUS_TEST_PG_BIN_DIR)");
        assert!(
            bin.is_absolute() && bin.join("initdb").is_file() && bin.join("pg_ctl").is_file(),
            "a disposable PostgreSQL initdb/pg_ctl toolchain is required"
        );
        let root = tempfile::Builder::new()
            .prefix("briareus-server-owner-wire-")
            .tempdir_in("/tmp")
            .unwrap();
        let data = root.path().join("data");
        let socket = root.path().join("socket");
        fs::create_dir(&socket).unwrap();
        let port = unused_port();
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
            .expect("cannot start disposable initdb");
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
            .expect("cannot launch disposable PostgreSQL");
        assert!(
            start.status.success(),
            "disposable postgres failed: {}",
            String::from_utf8_lossy(&start.stderr)
        );
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(
                sqlx::postgres::PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(port)
                    .username("postgres")
                    .password("synthetic-test-password")
                    .database("postgres"),
            )
            .await
            .expect("disposable PostgreSQL unavailable");
        sqlx::query(
            "CREATE TABLE public.runtime_settings (
                id INTEGER PRIMARY KEY,
                terminal_max_concurrent_processes INTEGER NOT NULL,
                terminal_max_exec_timeout_seconds INTEGER NOT NULL,
                terminal_max_job_runtime_seconds INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO public.runtime_settings VALUES (1,1,10,30)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0001_owner_terminal_policy.sql"))
            .execute(&pool)
            .await
            .expect("owner policy migration rejected fixture");
        Self {
            root,
            bin,
            port,
            _pool: pool,
        }
    }

    fn set_env(&self, command: &mut Command) {
        command
            .env("POSTGRES_HOST", "127.0.0.1")
            .env("POSTGRES_PORT", self.port.to_string())
            .env("POSTGRES_USERNAME", "postgres")
            .env("POSTGRES_DATABASE", "postgres")
            .env("POSTGRES_PASSWORD", "synthetic-test-password");
    }
}
impl Drop for TestPostgres {
    fn drop(&mut self) {
        let stopped = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(self.root.path().join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .output()
            .is_ok_and(|r| r.status.success());
        if !stopped {
            let empty = tempfile::tempdir().unwrap();
            let retained = std::mem::replace(&mut self.root, empty).keep();
            eprintln!("Review disposable PostgreSQL process before cleaning {retained:?}");
        }
    }
}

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
    async fn connect(url: String) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        let response = http
            .post(&url)
            .header("Accept", "application/json, text/event-stream")
            .json(
                &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
             "protocolVersion":"2025-03-26","capabilities":{},
             "clientInfo":{"name":"native-server-wire","version":"1"}}}),
            )
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "MCP init HTTP {}",
            response.status()
        );
        let session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let frame = mcp_json(&response.text().await.unwrap());
        assert_eq!(frame["result"]["serverInfo"]["version"], "git-a1b2c3d4e5f6");
        Self {
            http,
            url,
            session,
            id: 2,
        }
    }
    async fn request(&mut self, method: &str, params: Value) -> Value {
        let mut request = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream");
        if let Some(session) = self.session.as_deref() {
            request = request.header("Mcp-Session-Id", session);
        }
        let id = self.id;
        self.id += 1;
        let result = request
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

async fn inspect_catalog(client: &mut McpClient) -> BTreeSet<String> {
    let listing = client.request("tools/list", json!({})).await;
    let tools = listing["result"]["tools"]
        .as_array()
        .expect("tools/list result");
    let expected: Vec<Value> = serde_json::from_str(include_str!("../src/tools.json")).unwrap();
    assert_eq!(
        tools.len(),
        expected.len(),
        "Server public MCP tool catalog size"
    );
    let mut names = BTreeSet::new();
    for (definition, actual) in expected.iter().zip(tools) {
        let name = definition["name"].as_str().unwrap();
        names.insert(name.to_owned());
        for (key, value) in definition.as_object().unwrap() {
            assert_eq!(
                actual.get(key),
                Some(value),
                "Server MCP tool={name} field={key}"
            );
        }
    }
    assert_eq!(names.len(), 31);
    names
}
async fn exercise_tools(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    origin: &str,
) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    macro_rules! call {
        ($name:literal,$args:expr) => {{
            seen.insert($name.to_owned());
            client.tool($name, $args, false).await
        }};
        ($name:literal,$args:expr,error) => {{
            seen.insert($name.to_owned());
            client.tool($name, $args, true).await
        }};
    }
    let workflow = call!("read_project_workflow", json!({}));
    assert!(
        workflow["result"]
            .as_str()
            .is_some_and(|s| s.contains("name: server-project-workflow"))
    );
    call!("file_status", json!({}));
    call!("workspace_list", json!({}));
    call!("workspace_create", json!({"workspace_id":"fixture"}));
    call!("workspace_info", json!({"workspace_id":"fixture"}));
    call!("file_mkdir", json!({"path":"projects/fixture/test"}));
    let path = "projects/fixture/test/a.txt";
    call!("file_write_text", json!({"path":path,"content":"abc"}));
    assert_eq!(call!("file_info", json!({"path":path}))["size_bytes"], 3);
    assert_eq!(
        call!("file_read", json!({"path":path}))["data_base64"],
        "YWJj"
    );
    let hash = format!("{:x}", Sha256::digest(b"abc"));
    assert_eq!(call!("file_hash", json!({"path":path}))["sha256"], hash);
    assert_eq!(
        call!("file_list", json!({"path":"projects/fixture/test"}))["count"],
        1
    );
    call!(
        "file_write",
        json!({"path":path,"data_base64":STANDARD.encode(b"d"),"offset":3})
    );
    assert_eq!(
        call!("file_read", json!({"path":path}))["data_base64"],
        "YWJjZA=="
    );
    call!(
        "file_copy",
        json!({"source":path,"destination":format!("{path}.copy")})
    );
    call!(
        "file_move",
        json!({"source":format!("{path}.copy"),"destination":format!("{path}.move")})
    );
    call!("file_delete", json!({"path":format!("{path}.move")}));
    call!(
        "file_ingest",
        json!({"file":{"download_url":"https://127.0.0.1/secret"},
        "destination":format!("{path}.ingest")}),
        error
    );
    let inventory = call!("build_cache_status", json!({}));
    assert!(inventory["entries"].is_array());
    // This synthetic Server mount is intentionally NOT the canonical SSD path.
    // Prune must fail closed even for a requested dry run.
    call!("build_cache_prune", json!({"apply":false}), error);
    call!("terminal_status", json!({}));
    let status = call!("terminal_status", json!({}));
    assert_eq!(status["workspaces"], 1);
    assert_eq!(
        call!("workspace_list", json!({}))["workspaces"][0]["workspace_id"],
        "fixture"
    );
    assert_eq!(call!("job_list", json!({}))["jobs"], json!([]));
    let exec = call!(
        "terminal_exec",
        json!({
            "workspace_id":"fixture","command":"printf wire-ok","timeout_seconds":100
        })
    );
    assert_eq!(exec["stdout"], "wire-ok");
    assert_eq!(exec["exit_code"], 0);
    assert_eq!(exec["timeout_seconds"].as_f64(), Some(10.0));
    // The Panel is up as an unrelated OTLP fixture, but the Server must not
    // fetch its execution policy or the old Valkey permission cache.
    let admin = format!("{origin}/internal/server/terminal-policy");
    let policy_http = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = policy_http
        .get(&admin)
        .header(header::HOST, "server-mcp-hand:8000")
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), reqwest::StatusCode::OK);
    let initial: Value = get.json().await.unwrap();
    assert_eq!(initial["revision"], 1);
    assert_eq!(initial["policy"]["max_exec_timeout_seconds"], 10);

    // Every command observes latest owner-local PostgreSQL state.
    let change = policy_http
        .put(&admin)
        .header(header::HOST, "server-mcp-hand:8000")
        .bearer_auth(TOKEN)
        .json(&json!({"revision":1,"policy":policy(7)}))
        .send()
        .await
        .unwrap();
    assert_eq!(change.status(), reqwest::StatusCode::OK);
    let updated = call!(
        "terminal_exec",
        json!({"workspace_id":"fixture","command":"true"})
    );
    assert_eq!(updated["timeout_seconds"].as_f64(), Some(7.0));
    // A competing stale revision cannot silently override the owner.
    let stale = policy_http
        .put(&admin)
        .header(header::HOST, "server-mcp-hand:8000")
        .bearer_auth(TOKEN)
        .json(&json!({"revision":1,"policy":policy(10)}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
    let restore = policy_http
        .put(&admin)
        .header(header::HOST, "server-mcp-hand:8000")
        .bearer_auth(TOKEN)
        .json(&json!({"revision":2,"policy":policy(10)}))
        .send()
        .await
        .unwrap();
    assert_eq!(restore.status(), reqwest::StatusCode::OK);
    let recovered = call!(
        "terminal_exec",
        json!({"workspace_id":"fixture","command":"true"})
    );
    assert_eq!(recovered["timeout_seconds"].as_f64(), Some(10.0));
    assert_eq!(shared.lock().unwrap().policy_requests, 0);
    assert!(
        !shared
            .lock()
            .unwrap()
            .reads
            .iter()
            .any(|key| key == CACHE_KEY),
        "Server must not request the retired terminal permission cache"
    );
    let job = call!(
        "job_start",
        json!({
            "workspace_id":"fixture","command":"read line; printf 'received:%s' \"$line\"; sleep 20",
            "interactive":true
        })
    );
    let job_id = job["job_id"].as_str().expect("native job_id");
    let jid = json!({"job_id":job_id});
    call!("job_status", jid.clone());
    call!("job_list", json!({"workspace_id":"fixture"}));
    call!("job_resize", json!({"job_id":job_id,"cols":90,"rows":24}));
    call!(
        "job_write",
        json!({"job_id":job_id,"data":"wire-fixture\n"})
    );
    let mut cursor = 0_u64;
    let mut output = String::new();
    for _ in 0..15 {
        let read = call!(
            "job_read",
            json!({"job_id":job_id,"cursor":cursor,"wait_seconds":0.5})
        );
        if let Some(chunk) = read["output"].as_str() {
            output.push_str(chunk);
        }
        cursor = read["next_cursor"].as_u64().unwrap_or(cursor);
        if output.contains("received:wire-fixture") {
            break;
        }
    }
    assert!(
        output.contains("received:wire-fixture"),
        "PTY process data: {output}"
    );
    call!(
        "terminal_exec",
        json!({"workspace_id":"fixture","command":"true"}),
        error
    );
    assert_eq!(call!("job_status", jid.clone())["state"], "running");
    assert_eq!(call!("job_cancel", jid.clone())["state"], "cancelled");
    call!("job_wait", jid.clone());
    assert_eq!(call!("job_delete", jid.clone())["deleted"], true);
    assert_eq!(
        call!("job_cleanup", json!({"dry_run":true}))["dry_run"],
        true
    );
    assert_eq!(
        call!("workspace_delete", json!({"workspace_id":"fixture"}))["deleted"],
        true
    );
    call!("workspace_create", json!({"workspace_id":"fixture"}));
    call!("job_cleanup", json!({}));
    call!("workspace_delete", json!({"workspace_id":"fixture"}));
    call!("file_info", json!({"path":"../../outside"}), error);
    call!("file_info", json!({"path":"missing-file"}), error);
    call!("file_status", json!({"unexpected":true}), error);
    seen
}
async fn exercise_resources(client: &mut McpClient) {
    let resources = client.request("resources/list", json!({})).await;
    assert!(
        resources["result"]["resources"]
            .as_array()
            .is_some_and(|r| r
                .iter()
                .any(|entry| entry["uri"] == "skill://server-project-workflow/SKILL.md"))
    );
    let uri = "skill://server-project-workflow/SKILL.md";
    let skill = client.request("resources/read", json!({"uri":uri})).await;
    let content = skill["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(content.contains("name: server-project-workflow"));
    let manifest = client
        .request(
            "resources/read",
            json!({
                "uri":"skill://server-project-workflow/_manifest"
            }),
        )
        .await;
    let manifest: Value =
        serde_json::from_str(manifest["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(manifest["files"][0]["size"], content.len());
    assert_eq!(
        manifest["files"][0]["hash"],
        format!("sha256:{:x}", Sha256::digest(content.as_bytes()))
    );
    let prompts = client.request("prompts/list", json!({})).await;
    assert!(!prompts["result"]["prompts"].as_array().unwrap().is_empty());
    let prompt = client
        .request("prompts/get", json!({"name":"project_workflow"}))
        .await;
    assert!(!prompt["result"]["messages"].as_array().unwrap().is_empty());
    let skills = client.request("skills/list", json!({})).await;
    assert!(
        skills["result"]["skills"]
            .as_array()
            .is_some_and(|s| !s.is_empty())
    );
    let skill = client.request("skills/get", json!({"uri":uri})).await;
    assert!(
        skill.get("error").is_none_or(|e| e.is_null()),
        "skills/get: {skill}"
    );
    let fallback = client.tool("read_project_workflow", json!({}), false).await;
    assert!(
        fallback["result"]
            .as_str()
            .is_some_and(|s| s.contains("name: server-project-workflow"))
    );
}

#[derive(Clone, PartialEq, prost::Message)]
struct AnyValue {
    #[prost(string, tag = "1")]
    string_value: String,
}
#[derive(Clone, PartialEq, prost::Message)]
struct KeyValue {
    #[prost(string, tag = "1")]
    key: String,
    #[prost(message, optional, tag = "2")]
    value: Option<AnyValue>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Status {
    #[prost(int32, tag = "3")]
    code: i32,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Span {
    #[prost(bytes = "vec", tag = "1")]
    trace_id: Vec<u8>,
    #[prost(message, repeated, tag = "9")]
    attributes: Vec<KeyValue>,
    #[prost(message, optional, tag = "15")]
    status: Option<Status>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ScopeSpans {
    #[prost(message, repeated, tag = "2")]
    spans: Vec<Span>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ResourceSpans {
    #[prost(message, repeated, tag = "2")]
    scope_spans: Vec<ScopeSpans>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct TraceExport {
    #[prost(message, repeated, tag = "1")]
    resource_spans: Vec<ResourceSpans>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct LogRecord {
    #[prost(int32, tag = "2")]
    severity_number: i32,
    #[prost(string, tag = "3")]
    severity_text: String,
    #[prost(bytes = "vec", tag = "9")]
    trace_id: Vec<u8>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ScopeLogs {
    #[prost(message, repeated, tag = "2")]
    log_records: Vec<LogRecord>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ResourceLogs {
    #[prost(message, repeated, tag = "2")]
    scope_logs: Vec<ScopeLogs>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct LogExport {
    #[prost(message, repeated, tag = "1")]
    resource_logs: Vec<ResourceLogs>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Metric {
    #[prost(string, tag = "1")]
    name: String,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ScopeMetrics {
    #[prost(message, repeated, tag = "2")]
    metrics: Vec<Metric>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ResourceMetrics {
    #[prost(message, repeated, tag = "2")]
    scope_metrics: Vec<ScopeMetrics>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct MetricExport {
    #[prost(message, repeated, tag = "1")]
    resource_metrics: Vec<ResourceMetrics>,
}
fn decode_telemetry(state: &FixtureState) -> (Vec<Span>, Vec<LogRecord>, BTreeSet<String>) {
    use prost::Message;
    let traces = state
        .otlp
        .get("/v1/traces")
        .into_iter()
        .flatten()
        .flat_map(|bytes| {
            TraceExport::decode(bytes.as_slice())
                .unwrap()
                .resource_spans
        })
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .collect();
    let logs = state
        .otlp
        .get("/v1/logs")
        .into_iter()
        .flatten()
        .flat_map(|bytes| LogExport::decode(bytes.as_slice()).unwrap().resource_logs)
        .flat_map(|resource| resource.scope_logs)
        .flat_map(|scope| scope.log_records)
        .collect();
    let metrics = state
        .otlp
        .get("/v1/metrics")
        .into_iter()
        .flatten()
        .flat_map(|bytes| {
            MetricExport::decode(bytes.as_slice())
                .unwrap()
                .resource_metrics
        })
        .flat_map(|resource| resource.scope_metrics)
        .flat_map(|scope| scope.metrics)
        .map(|metric| metric.name)
        .collect();
    (traces, logs, metrics)
}
async fn check_telemetry(shared: &Arc<Mutex<FixtureState>>) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let (completed, diagnostics) = {
            let state = shared.lock().unwrap();
            let (spans, logs, metrics) = decode_telemetry(&state);
            let rejected: Vec<_> = spans
                .iter()
                .filter(|span| {
                    span.attributes.iter().any(|a| {
                        a.key == "mcp.outcome"
                            && a.value
                                .as_ref()
                                .is_some_and(|v| v.string_value == "caller_rejected")
                    })
                })
                .collect();
            let status_ok = rejected
                .iter()
                .all(|span| span.status.as_ref().is_none_or(|status| status.code == 0));
            let has_error = spans
                .iter()
                .any(|span| span.status.as_ref().is_some_and(|status| status.code == 2));
            let has_warning = logs.iter().any(|record| record.severity_text == "WARNING");
            let has_error_log = logs.iter().any(|record| record.severity_text == "ERROR");
            let has_metrics = ["mcp.tool.calls", "mcp.tool.errors", "mcp.tool.rejections"]
                .iter()
                .all(|name| metrics.contains(*name));
            let correlated = logs.iter().any(|record| {
                rejected
                    .iter()
                    .any(|span| !span.trace_id.is_empty() && span.trace_id == record.trace_id)
            });
            let completed = !rejected.is_empty()
                && status_ok
                && has_error
                && has_warning
                && has_error_log
                && has_metrics
                && correlated;
            if completed {
                assert!(
                    state.otlp.values().flatten().all(|body| {
                        !body
                            .windows(b"wire-fixture".len())
                            .any(|part| part == b"wire-fixture")
                    }),
                    "private terminal payload exported"
                );
            }
            (
                completed,
                format!(
                    "rejected={} errors={has_error} WARN={has_warning} ERROR={has_error_log} metrics={metrics:?} correlated={correlated}",
                    rejected.len()
                ),
            )
        };
        if completed {
            break;
        }
        assert!(Instant::now() < deadline, "OTLP incomplete: {diagnostics}");
        sleep(Duration::from_millis(80)).await;
    }
}
fn assert_no_legacy_panel_audit(shared: &Arc<Mutex<FixtureState>>) {
    let state = shared.lock().unwrap();
    assert!(
        state.events.is_empty(),
        "Server must not send per-tool MCP audit to the removed Panel API endpoint"
    );
}
#[tokio::test]
async fn full_server_mcp_wire_policy_jobs_skills_audit_and_otel() {
    let shared = Arc::new(Mutex::new(FixtureState::new()));
    let panel = PanelServer::start(Arc::clone(&shared)).await;
    let cache = ValkeyServer::start(Arc::clone(&shared)).await;
    let postgres = TestPostgres::start().await;
    let isolated = tempfile::tempdir().unwrap();
    let port = unused_port();
    let workspace = isolated.path().join("workspace");
    let home = isolated.path().join("home");
    let cache_root = isolated.path().join("cache");
    let log_file = isolated.path().join("server.log");
    let out = fs::File::create(&log_file).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-server"));
    command
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
        )
        .env("SERVER_MOUNT_PATH", &workspace)
        .env("TERMINAL_HOME", &home)
        .env("TERMINAL_CACHE_ROOT", &cache_root)
        .env("BRIAREUS_SERVICE_TOKEN", TOKEN)
        .env("DEPLOYMENT_ENVIRONMENT", "fixture")
        .env("BIND_HOST", "127.0.0.1")
        .env("PORT", port.to_string())
        .env("RUST_MCP_DISCOVERY_ENABLED", "true")
        .env("VALKEY_URL", format!("redis://127.0.0.1:{}/0", cache.port))
        .env("VALKEY_USERNAME", "default")
        .env("VALKEY_PASSWORD", TOKEN)
        .env("OTEL_ENDPOINT", &panel.url)
        .env("OTEL_BEARER_TOKEN", OTEL_TOKEN)
        .env("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000")
        .env("SOURCE_COMMIT", "A1B2C3D4E5F6A7B8")
        .env("TERMINAL_AUTO_CLEANUP_ENABLED", "false")
        .stdout(Stdio::from(out.try_clone().unwrap()))
        .stderr(Stdio::from(out));
    postgres.set_env(&mut command);
    let mut process = Process(command.spawn().unwrap());
    let url = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "Server exited before readiness: {}",
            fs::read_to_string(&log_file).unwrap_or_default()
        );
        if let Ok(response) = http.get(format!("{url}/health")).send().await
            && response.status().is_success()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Server readiness timed out: {}",
            fs::read_to_string(&log_file).unwrap_or_default()
        );
        sleep(Duration::from_millis(60)).await;
    }
    let discovery: Value = http
        .get(format!("{url}/health/discovery"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(discovery["ready"], true);
    {
        let state = shared.lock().unwrap();
        let inventory = state
            .values
            .get("briareus:v1:services:fixture:inventory:server")
            .expect("Server discovery inventory");
        assert_eq!(
            serde_json::from_str::<Value>(inventory).unwrap(),
            json!({"id":"server","name":"Server","group":"infrastructure"})
        );
        assert!(state.values.keys().any(|k| k.contains(":lease:server:")));
    }
    let mut client = McpClient::connect(format!("{url}/mcp")).await;
    let catalog = inspect_catalog(&mut client).await;
    let called = exercise_tools(&mut client, &shared, &url).await;
    assert_eq!(
        called, catalog,
        "every captured Server MCP tool must be invoked"
    );
    exercise_resources(&mut client).await;
    let fallback = McpClient::connect(format!("{url}/mcp")).await;
    drop(fallback);
    // Retain original administrative HTTP consumer acceptance in a live Rust
    // API integration test, with this disposable Server and synthetic Valkey.
    let api_manifest =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../control-panel/api/Cargo.toml");
    let verification = tokio::process::Command::new("cargo")
        .args(["test", "--locked", "--manifest-path"])
        .arg(&api_manifest)
        .args([
            "--lib",
            "acceptance::server_panel_wire",
            "--",
            "--ignored",
            "--exact",
        ])
        .env("BRIAREUS_TEST_SERVER_FIXTURE_ORIGIN", &url)
        .env(
            "BRIAREUS_TEST_SERVER_FIXTURE_CACHE_PORT",
            cache.port.to_string(),
        )
        .output()
        .await
        .unwrap();
    assert!(
        verification.status.success(),
        "native Panel consumer acceptance failed: {}",
        String::from_utf8_lossy(&verification.stderr)
    );
    // SAFETY: this is our own currently live subprocess, not a deployed Hand.
    assert_eq!(
        unsafe { libc::kill(process.0.id() as i32, libc::SIGTERM) },
        0
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = process.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "Server failed graceful shutdown: {}",
            fs::read_to_string(&log_file).unwrap_or_default()
        );
        sleep(Duration::from_millis(50)).await;
    };
    assert!(
        status.success(),
        "Server graceful shutdown: {}",
        fs::read_to_string(&log_file).unwrap_or_default()
    );
    {
        let state = shared.lock().unwrap();
        assert_eq!(state.policy_requests, 0);
        assert!(!state.reads.iter().any(|key| key == CACHE_KEY));
        assert!(
            !state
                .values
                .keys()
                .any(|key| key.contains(":lease:server:")),
            "Server lease not withdrawn"
        );
    }
    assert_no_legacy_panel_audit(&shared);
    check_telemetry(&shared).await;
}
