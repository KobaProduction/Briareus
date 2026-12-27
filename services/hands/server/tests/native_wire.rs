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
fn resp_length(line: &str, prefix: char) -> usize {
    line.strip_prefix(prefix)
        .expect("RESP header prefix")
        .trim()
        .parse()
        .expect("RESP header length")
}

async fn read_bulk(reader: &mut BufReader<TcpStream>) -> std::io::Result<String> {
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let len = resp_length(&line, '$');
    let mut bytes = vec![0; len + 2];
    reader.read_exact(&mut bytes).await?;
    assert!(bytes.ends_with(b"\r\n"));
    bytes.truncate(len);
    Ok(String::from_utf8(bytes).unwrap())
}

async fn read_command(reader: &mut BufReader<TcpStream>) -> std::io::Result<Option<Vec<String>>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let count = resp_length(&line, '*');
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        args.push(read_bulk(reader).await?);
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
    fn set_fixture_value(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        assert!(
            args[1].starts_with("briareus:v1:services:fixture:"),
            "unexpected Valkey key {}",
            args[1]
        );
        if args[1].contains(":lease:") {
            assert_eq!(&args[3..], ["EX", "20"]);
        }
        state.values.insert(args[1].clone(), args[2].clone());
        b"+OK\r\n".to_vec()
    }

    fn scan_fixture_values(state: &FixtureState, args: &[String]) -> Vec<u8> {
        let prefix = args[3].trim_end_matches('*');
        let matching: Vec<String> = state
            .values
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        let mut reply = b"*2\r\n$1\r\n0\r\n".to_vec();
        reply.extend(resp_array(&matching));
        reply
    }

    fn get_fixture_value(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        state.reads.push(args[1].clone());
        state
            .values
            .get(&args[1])
            .map_or_else(|| b"$-1\r\n".to_vec(), |value| resp_bulk(value))
    }

    fn delete_fixture_value(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        if state.values.remove(&args[1]).is_some() {
            b":1\r\n".to_vec()
        } else {
            b":0\r\n".to_vec()
        }
    }

    fn authenticated_reply(state: &mut FixtureState, args: &[String]) -> Vec<u8> {
        match args.first().map(String::as_str).unwrap_or("") {
            "GET" if args.len() == 2 => Self::get_fixture_value(state, args),
            "CLIENT" if args.get(1).map(String::as_str) == Some("SETINFO") => b"+OK\r\n".to_vec(),
            "SET" if args.len() >= 3 => Self::set_fixture_value(state, args),
            "DEL" if args.len() == 2 => Self::delete_fixture_value(state, args),
            "SCAN" if args.len() >= 4 => Self::scan_fixture_values(state, args),
            _ => b"-ERR unexpected fixture command\r\n".to_vec(),
        }
    }

    fn fixture_reply(
        state: &mut FixtureState,
        args: &[String],
        authenticated: &mut bool,
    ) -> Vec<u8> {
        if args == ["AUTH", "default", TOKEN] {
            *authenticated = true;
            return b"+OK\r\n".to_vec();
        }
        if !*authenticated {
            return b"-NOAUTH\r\n".to_vec();
        }
        Self::authenticated_reply(state, args)
    }

    async fn serve_client(socket: tokio::net::TcpStream, shared: Arc<Mutex<FixtureState>>) {
        let mut reader = BufReader::new(socket);
        let mut authenticated = false;
        while let Ok(Some(args)) = read_command(&mut reader).await {
            let response = {
                let mut state = shared.lock().unwrap();
                Self::fixture_reply(&mut state, &args, &mut authenticated)
            };
            if reader.get_mut().write_all(&response).await.is_err() {
                break;
            }
        }
    }

    async fn serve_listener(listener: TcpListener, shared: Arc<Mutex<FixtureState>>) {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(Self::serve_client(socket, Arc::clone(&shared)));
        }
    }

    async fn start(shared: Arc<Mutex<FixtureState>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(Self::serve_listener(listener, shared));
        Self { port, task }
    }
}

#[derive(Clone)]
struct TelemetryState(Arc<Mutex<FixtureState>>);
fn capture_otel(
    shared: &Arc<Mutex<FixtureState>>,
    path: &str,
    headers: &HeaderMap,
    body: Bytes,
) -> Response {
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer fixture-otel-token"),
    );
    shared
        .lock()
        .unwrap()
        .otlp
        .entry(path.to_owned())
        .or_default()
        .push(body.to_vec());
    StatusCode::OK.into_response()
}

async fn telemetry_handler(
    State(TelemetryState(shared)): State<TelemetryState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    if method == Method::POST && path.starts_with("/v1/") {
        return capture_otel(&shared, path, &headers, body);
    }
    shared.lock().unwrap().unexpected_http += 1;
    StatusCode::NOT_FOUND.into_response()
}
struct TelemetryServer {
    url: String,
    task: JoinHandle<()>,
}
impl Drop for TelemetryServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl TelemetryServer {
    async fn start(shared: Arc<Mutex<FixtureState>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(telemetry_handler))
            .with_state(TelemetryState(shared));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, task }
    }
}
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

fn catalog_fields_match(expected: &[Value], actual: &[Value]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (definition, tool) in expected.iter().zip(actual) {
        let name = definition["name"].as_str().unwrap();
        names.insert(name.to_owned());
        for (key, value) in definition.as_object().unwrap() {
            assert_eq!(
                tool.get(key),
                Some(value),
                "Server MCP tool={name} field={key}"
            );
        }
    }
    names
}

async fn inspect_catalog(client: &mut McpClient) -> BTreeSet<String> {
    let listing = client.request("tools/list", json!({})).await;
    let tools = listing["result"]["tools"]
        .as_array()
        .expect("tools/list result");
    let mut expected: Vec<Value> = serde_json::from_str(include_str!("../src/tools.json")).unwrap();
    expected.push(json!(briareus_guidance::help::tool()));
    assert_eq!(
        tools.len(),
        expected.len(),
        "Server public MCP tool catalog size"
    );
    let names = catalog_fields_match(&expected, tools);
    assert_eq!(names.len(), 32);
    names
}
struct ToolChecks<'a> {
    client: &'a mut McpClient,
    seen: BTreeSet<String>,
}

impl<'a> ToolChecks<'a> {
    fn new(client: &'a mut McpClient) -> Self {
        Self {
            client,
            seen: BTreeSet::new(),
        }
    }

    async fn call(&mut self, name: &'static str, args: Value, error: bool) -> Value {
        self.seen.insert(name.into());
        self.client.tool(name, args, error).await
    }

    async fn workflow_and_workspace(&mut self) {
        let help = self
            .call("get_help", json!({"tool":"get_help"}), false)
            .await;
        assert_eq!(help["name"], "get_help");
        let workflow = self.call("read_project_workflow", json!({}), false).await;
        assert!(
            workflow["result"]
                .as_str()
                .is_some_and(|text| text.contains("name: server-project-workflow"))
        );
        self.call("file_status", json!({}), false).await;
        self.call("workspace_list", json!({}), false).await;
        self.call("workspace_create", json!({"workspace_id":"fixture"}), false)
            .await;
        self.call("workspace_info", json!({"workspace_id":"fixture"}), false)
            .await;
        self.call("file_mkdir", json!({"path":"projects/fixture/test"}), false)
            .await;
    }

    async fn assert_file_digest(&mut self, path: &str) {
        let hash = format!("{:x}", Sha256::digest(b"abc"));
        assert_eq!(
            self.call("file_hash", json!({"path":path}), false).await["sha256"],
            hash
        );
    }

    async fn assert_written_file(&mut self, path: &str) {
        self.call(
            "file_write_text",
            json!({"path":path,"content":"abc"}),
            false,
        )
        .await;
        assert_eq!(
            self.call("file_info", json!({"path":path}), false).await["size_bytes"],
            3
        );
        assert_eq!(
            self.call("file_read", json!({"path":path}), false).await["data_base64"],
            "YWJj"
        );
        self.assert_file_digest(path).await;
    }

    async fn assert_appended_file(&mut self, path: &str) {
        self.call(
            "file_write",
            json!({
                "path":path,"data_base64":STANDARD.encode(b"d"),"offset":3
            }),
            false,
        )
        .await;
        assert_eq!(
            self.call("file_read", json!({"path":path}), false).await["data_base64"],
            "YWJjZA=="
        );
    }

    async fn file_content(&mut self) {
        let path = "projects/fixture/test/a.txt";
        self.assert_written_file(path).await;
        assert_eq!(
            self.call("file_list", json!({"path":"projects/fixture/test"}), false,)
                .await["count"],
            1
        );
        self.assert_appended_file(path).await;
    }

    async fn copy_and_move_file(&mut self, path: &str) {
        self.call(
            "file_copy",
            json!({
                "source":path,"destination":format!("{path}.copy")
            }),
            false,
        )
        .await;
        self.call(
            "file_move",
            json!({
                "source":format!("{path}.copy"),"destination":format!("{path}.move")
            }),
            false,
        )
        .await;
        self.call("file_delete", json!({"path":format!("{path}.move")}), false)
            .await;
    }

    async fn file_mutations(&mut self) {
        let path = "projects/fixture/test/a.txt";
        self.copy_and_move_file(path).await;
        self.call(
            "file_ingest",
            json!({
                "file":{"download_url":"https://127.0.0.1/secret"},
                "destination":format!("{path}.ingest")
            }),
            true,
        )
        .await;
    }

    async fn cache_status(&mut self) {
        let inventory = self.call("build_cache_status", json!({}), false).await;
        assert!(inventory["entries"].is_array());
        // Synthetic mount is not canonical SSD: even dry-run must fail closed.
        self.call("build_cache_prune", json!({"apply":false}), true)
            .await;
    }

    async fn assert_initial_registry(&mut self) {
        self.call("terminal_status", json!({}), false).await;
        let status = self.call("terminal_status", json!({}), false).await;
        assert_eq!(status["workspaces"], 1);
        assert_eq!(
            self.call("workspace_list", json!({}), false).await["workspaces"][0]["workspace_id"],
            "fixture"
        );
        assert_eq!(
            self.call("job_list", json!({}), false).await["jobs"],
            json!([])
        );
    }

    async fn initial_terminal(&mut self) {
        self.assert_initial_registry().await;
        let exec = self
            .call(
                "terminal_exec",
                json!({
                    "workspace_id":"fixture","command":"printf wire-ok","timeout_seconds":100
                }),
                false,
            )
            .await;
        assert_eq!(exec["stdout"], "wire-ok");
        assert_eq!(exec["exit_code"], 0);
        assert_eq!(exec["timeout_seconds"].as_f64(), Some(10.0));
    }

    async fn policy_get(&self, http: &reqwest::Client, admin: &str) {
        let response = http
            .get(admin)
            .header(header::HOST, "server-mcp-hand:8000")
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let initial: Value = response.json().await.unwrap();
        assert_eq!(initial["revision"], 1);
        assert_eq!(initial["policy"]["max_exec_timeout_seconds"], 10);
    }

    async fn policy_write(
        http: &reqwest::Client,
        admin: &str,
        revision: u64,
        timeout: u64,
        expected: reqwest::StatusCode,
    ) {
        let response = http
            .put(admin)
            .header(header::HOST, "server-mcp-hand:8000")
            .bearer_auth(TOKEN)
            .json(&json!({"revision":revision,"policy":policy(timeout)}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }

    async fn assert_timeout(&mut self, expected: f64) {
        let result = self
            .call(
                "terminal_exec",
                json!({
                    "workspace_id":"fixture","command":"true"
                }),
                false,
            )
            .await;
        assert_eq!(result["timeout_seconds"].as_f64(), Some(expected));
    }

    async fn owner_policy(&mut self, shared: &Arc<Mutex<FixtureState>>, origin: &str) {
        // The synthetic OTLP collector is not an execution-policy authority.
        let admin = format!("{origin}/internal/server/terminal-policy");
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        self.policy_get(&http, &admin).await;
        Self::policy_write(&http, &admin, 1, 7, reqwest::StatusCode::OK).await;
        self.assert_timeout(7.0).await;
        Self::policy_write(&http, &admin, 1, 10, reqwest::StatusCode::CONFLICT).await;
        Self::policy_write(&http, &admin, 2, 10, reqwest::StatusCode::OK).await;
        self.assert_timeout(10.0).await;
        assert_no_panel_policy_reads(shared);
    }

    async fn configure_started_job(&mut self, id: &str) {
        self.call("job_status", json!({"job_id":id}), false).await;
        self.call("job_list", json!({"workspace_id":"fixture"}), false)
            .await;
        self.call(
            "job_resize",
            json!({"job_id":id,"cols":90,"rows":24}),
            false,
        )
        .await;
        self.call(
            "job_write",
            json!({"job_id":id,"data":"wire-fixture\n"}),
            false,
        )
        .await;
    }

    async fn start_interactive_job(&mut self) -> String {
        let job = self
            .call(
                "job_start",
                json!({
                    "workspace_id":"fixture",
                    "command":"read line; printf 'received:%s' \"$line\"; sleep 20",
                    "interactive":true
                }),
                false,
            )
            .await;
        let id = job["job_id"].as_str().expect("native job_id").to_owned();
        self.configure_started_job(&id).await;
        id
    }

    async fn next_output(&mut self, id: &str, cursor: u64) -> Value {
        self.call(
            "job_read",
            json!({
                "job_id":id,"cursor":cursor,"wait_seconds":0.5
            }),
            false,
        )
        .await
    }

    fn extend_output(output: &mut String, cursor: &mut u64, read: &Value) -> bool {
        if let Some(chunk) = read["output"].as_str() {
            output.push_str(chunk);
        }
        *cursor = read["next_cursor"].as_u64().unwrap_or(*cursor);
        output.contains("received:wire-fixture")
    }

    async fn receive_interactive_output(&mut self, id: &str) {
        let mut cursor = 0_u64;
        let mut output = String::new();
        for _ in 0..15 {
            let read = self.next_output(id, cursor).await;
            if Self::extend_output(&mut output, &mut cursor, &read) {
                break;
            }
        }
        assert!(
            output.contains("received:wire-fixture"),
            "PTY process data: {output}"
        );
    }

    async fn assert_job_cancelled(&mut self, job: Value) {
        assert_eq!(
            self.call("job_status", job.clone(), false).await["state"],
            "running"
        );
        assert_eq!(
            self.call("job_cancel", job.clone(), false).await["state"],
            "cancelled"
        );
        self.call("job_wait", job.clone(), false).await;
        assert_eq!(self.call("job_delete", job, false).await["deleted"], true);
    }

    async fn finish_interactive_job(&mut self, id: &str) {
        self.call(
            "terminal_exec",
            json!({
                "workspace_id":"fixture","command":"true"
            }),
            true,
        )
        .await;
        self.assert_job_cancelled(json!({"job_id":id})).await;
    }

    async fn assert_invalid_file_calls(&mut self) {
        self.call("file_info", json!({"path":"../../outside"}), true)
            .await;
        self.call("file_info", json!({"path":"missing-file"}), true)
            .await;
        self.call("file_status", json!({"unexpected":true}), true)
            .await;
    }

    async fn cleanup_and_errors(&mut self) {
        assert_eq!(
            self.call("job_cleanup", json!({"dry_run":true}), false)
                .await["dry_run"],
            true
        );
        assert_eq!(
            self.call("workspace_delete", json!({"workspace_id":"fixture"}), false)
                .await["deleted"],
            true
        );
        self.call("workspace_create", json!({"workspace_id":"fixture"}), false)
            .await;
        self.call("job_cleanup", json!({}), false).await;
        self.call("workspace_delete", json!({"workspace_id":"fixture"}), false)
            .await;
        self.assert_invalid_file_calls().await;
    }
}

fn assert_no_panel_policy_reads(shared: &Arc<Mutex<FixtureState>>) {
    let state = shared.lock().unwrap();
    assert_eq!(state.unexpected_http, 0, "unexpected Panel HTTP callback");
    assert!(
        !state
            .reads
            .iter()
            .any(|key| key.contains(":system:runtime:terminal")),
        "Server must not request the retired terminal permission cache"
    );
}

async fn exercise_tools(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    origin: &str,
) -> BTreeSet<String> {
    let mut session = ToolChecks::new(client);
    session.workflow_and_workspace().await;
    session.file_content().await;
    session.file_mutations().await;
    session.cache_status().await;
    session.initial_terminal().await;
    session.owner_policy(shared, origin).await;
    let job = session.start_interactive_job().await;
    session.receive_interactive_output(&job).await;
    session.finish_interactive_job(&job).await;
    session.cleanup_and_errors().await;
    session.seen
}
async fn inspect_skill_resource(client: &mut McpClient) -> String {
    let resources = client.request("resources/list", json!({})).await;
    assert!(
        resources["result"]["resources"]
            .as_array()
            .is_some_and(|items| items
                .iter()
                .any(|entry| entry["uri"] == "skill://server-project-workflow/SKILL.md"))
    );
    let uri = "skill://server-project-workflow/SKILL.md";
    let skill = client.request("resources/read", json!({"uri":uri})).await;
    let content = skill["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(content.contains("name: server-project-workflow"));
    content.to_owned()
}

async fn inspect_skill_manifest(client: &mut McpClient, content: &str) {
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
}

async fn inspect_prompts(client: &mut McpClient) {
    let prompts = client.request("prompts/list", json!({})).await;
    assert!(!prompts["result"]["prompts"].as_array().unwrap().is_empty());
    let prompt = client
        .request("prompts/get", json!({"name":"project_workflow"}))
        .await;
    assert!(!prompt["result"]["messages"].as_array().unwrap().is_empty());
}

async fn inspect_prompt_and_skills(client: &mut McpClient) {
    inspect_prompts(client).await;
    let skills = client.request("skills/list", json!({})).await;
    assert!(
        skills["result"]["skills"]
            .as_array()
            .is_some_and(|skills| !skills.is_empty())
    );
    let skill = client
        .request(
            "skills/get",
            json!({"uri":"skill://server-project-workflow/SKILL.md"}),
        )
        .await;
    assert!(
        skill.get("error").is_none_or(|error| error.is_null()),
        "skills/get: {skill}"
    );
}

async fn inspect_workflow_tool(client: &mut McpClient) {
    let fallback = client.tool("read_project_workflow", json!({}), false).await;
    assert!(
        fallback["result"]
            .as_str()
            .is_some_and(|text| text.contains("name: server-project-workflow"))
    );
}

async fn exercise_resources(client: &mut McpClient) {
    let content = inspect_skill_resource(client).await;
    inspect_skill_manifest(client, &content).await;
    inspect_prompt_and_skills(client).await;
    inspect_workflow_tool(client).await;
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
fn trace_spans(state: &FixtureState) -> Vec<Span> {
    use prost::Message;
    state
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
        .collect()
}

fn log_records(state: &FixtureState) -> Vec<LogRecord> {
    use prost::Message;
    state
        .otlp
        .get("/v1/logs")
        .into_iter()
        .flatten()
        .flat_map(|bytes| LogExport::decode(bytes.as_slice()).unwrap().resource_logs)
        .flat_map(|resource| resource.scope_logs)
        .flat_map(|scope| scope.log_records)
        .collect()
}

fn metric_names(state: &FixtureState) -> BTreeSet<String> {
    use prost::Message;
    state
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
        .collect()
}

struct TelemetryEvidence {
    spans: Vec<Span>,
    logs: Vec<LogRecord>,
    metrics: BTreeSet<String>,
}

impl TelemetryEvidence {
    fn new(state: &FixtureState) -> Self {
        let (spans, logs, metrics) = decode_telemetry(state);
        Self {
            spans,
            logs,
            metrics,
        }
    }

    fn rejected_spans(&self) -> Vec<&Span> {
        self.spans
            .iter()
            .filter(|span| {
                span.attributes.iter().any(|attribute| {
                    attribute.key == "mcp.outcome"
                        && attribute
                            .value
                            .as_ref()
                            .is_some_and(|value| value.string_value == "caller_rejected")
                })
            })
            .collect()
    }

    fn correlated(&self, rejected: &[&Span]) -> bool {
        self.logs.iter().any(|record| {
            rejected
                .iter()
                .any(|span| !span.trace_id.is_empty() && span.trace_id == record.trace_id)
        })
    }

    fn required_signal_metadata(&self) -> bool {
        self.logs
            .iter()
            .any(|record| record.severity_text == "WARNING")
            && self
                .logs
                .iter()
                .any(|record| record.severity_text == "ERROR")
            && ["mcp.tool.calls", "mcp.tool.errors", "mcp.tool.rejections"]
                .iter()
                .all(|name| self.metrics.contains(*name))
    }

    fn complete(&self, rejected: &[&Span]) -> bool {
        !rejected.is_empty()
            && rejected
                .iter()
                .all(|span| span.status.as_ref().is_none_or(|status| status.code == 0))
            && self
                .spans
                .iter()
                .any(|span| span.status.as_ref().is_some_and(|status| status.code == 2))
            && self.required_signal_metadata()
            && self.correlated(rejected)
    }

    fn diagnostics(&self, rejected: &[&Span]) -> String {
        let errors = self
            .spans
            .iter()
            .any(|span| span.status.as_ref().is_some_and(|status| status.code == 2));
        let warning = self
            .logs
            .iter()
            .any(|record| record.severity_text == "WARNING");
        let error_log = self
            .logs
            .iter()
            .any(|record| record.severity_text == "ERROR");
        format!(
            "rejected={} errors={errors} WARN={warning} ERROR={error_log} metrics={:?} correlated={}",
            rejected.len(),
            self.metrics,
            self.correlated(rejected)
        )
    }
}

fn assert_telemetry_private(state: &FixtureState) {
    assert!(
        state.otlp.values().flatten().all(|body| !body
            .windows(b"wire-fixture".len())
            .any(|part| part == b"wire-fixture")),
        "private terminal payload exported"
    );
}

fn telemetry_observation(state: &FixtureState) -> (bool, String) {
    let evidence = TelemetryEvidence::new(state);
    let rejected = evidence.rejected_spans();
    let completed = evidence.complete(&rejected);
    if completed {
        assert_telemetry_private(state);
    }
    (completed, evidence.diagnostics(&rejected))
}

type DecodedTelemetry = (Vec<Span>, Vec<LogRecord>, BTreeSet<String>);

fn decode_telemetry(state: &FixtureState) -> DecodedTelemetry {
    (trace_spans(state), log_records(state), metric_names(state))
}
async fn check_telemetry(shared: &Arc<Mutex<FixtureState>>) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let (completed, diagnostics) = telemetry_observation(&shared.lock().unwrap());
        if completed {
            break;
        }
        assert!(Instant::now() < deadline, "OTLP incomplete: {diagnostics}");
        sleep(Duration::from_millis(80)).await;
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
