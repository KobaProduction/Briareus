//! Real native HTTP-to-Unix-socket-to-stdio contracts over disposable projects.
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, CallToolResponse, CallToolResult},
    service::RunningService,
    transport::StreamableHttpClientTransport,
};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

type Client = RunningService<RoleClient, ()>;

fn binary(name: &str) -> PathBuf {
    // Cargo supplies the final target path even when a separate managed
    // build directory contains the test executable and intermediate objects.
    let path = match name {
        "briareus-serena" => env!("CARGO_BIN_EXE_briareus-serena"),
        "serena-contract-engine" => env!("CARGO_BIN_EXE_serena-contract-engine"),
        _ => panic!("unknown contract binary: {name}"),
    };
    let binary = PathBuf::from(path);
    assert!(
        binary.is_file(),
        "missing contract binary: {}",
        binary.display()
    );
    binary
}

struct Fixture {
    workspace: PathBuf,
    root: TempDir,
    process: Option<Child>,
    engine_process: Option<Child>,
    port: u16,
}

fn engine_supervisor() -> PathBuf {
    // The private multi-project runtime is owned and versioned by the
    // independently checked out KobaProduction/serena-mcp repository.
    let supervisor = PathBuf::from(
        std::env::var_os("SERENA_MANAGED_ENGINE_SCRIPT").expect(
            "Set SERENA_MANAGED_ENGINE_SCRIPT to the pinned serena-mcp/src/serena/managed_engine.py fixture",
        ),
    );
    assert!(
        supervisor.is_file(),
        "missing external Serena manager fixture"
    );
    supervisor
}

fn fixture_workspace() -> (PathBuf, TempDir) {
    let workspace = PathBuf::from(
        std::env::var_os("SERENA_TEST_WORKSPACE").unwrap_or_else(|| "/workspace".into()),
    )
    .canonicalize()
    .unwrap();
    let temp = PathBuf::from(
        std::env::var_os("SERENA_TEST_TEMP_ROOT")
            .unwrap_or_else(|| workspace.as_os_str().to_owned()),
    )
    .canonicalize()
    .unwrap();
    assert!(temp.starts_with(&workspace));
    let root = fixture_projects(temp);
    (workspace, root)
}

fn fixture_projects(temp: PathBuf) -> TempDir {
    let root = tempfile::Builder::new()
        .prefix("serena-contract-")
        .tempdir_in(temp)
        .unwrap();
    for name in ["alpha", "beta", "gamma"] {
        fs::create_dir(root.path().join(name)).unwrap();
        fs::write(root.path().join(name).join("marker.txt"), name).unwrap();
    }
    root
}

impl Fixture {
    async fn new(limit: usize) -> Self {
        Self::with_engine(limit, &binary("serena-contract-engine")).await
    }

    async fn with_engine(limit: usize, engine: &Path) -> Self {
        let (workspace, root) = fixture_workspace();
        let mut fixture = Self {
            workspace,
            root,
            process: None,
            engine_process: None,
            port: 0,
        };
        fixture.start_engine(limit, engine).await;
        fixture.start(limit, engine).await;
        fixture
    }

    async fn start_engine(&mut self, limit: usize, engine: &Path) {
        assert!(self.engine_process.is_none());
        self.engine_process = Some(self.spawn_engine(limit, engine));
        self.wait_for_engine().await;
    }

    fn spawn_engine(&self, limit: usize, engine: &Path) -> Child {
        let supervisor = engine_supervisor();
        Command::new("python3")
            .arg(supervisor)
            .arg("--command")
            .arg(engine)
            .env("SERVER_MOUNT_PATH", &self.workspace)
            .env("SERENA_STATE_ROOT", self.root.path().join("state"))
            .env("SERENA_MAX_PROCESSES", limit.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap()
    }

    async fn wait_for_engine(&mut self) {
        timeout(Duration::from_secs(10), async {
            while !self.folder("state/.engine.sock").exists() {
                assert!(
                    self.engine_process
                        .as_mut()
                        .unwrap()
                        .try_wait()
                        .unwrap()
                        .is_none(),
                    "engine exited before readiness"
                );
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("engine did not start");
    }

    async fn start(&mut self, limit: usize, _engine: &Path) {
        assert!(self.process.is_none());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        self.port = listener.local_addr().unwrap().port();
        drop(listener);
        self.process = Some(self.spawn_hand(limit));
        self.wait_for_hand().await;
    }

    fn spawn_hand(&self, limit: usize) -> Child {
        self.hand_command(limit).spawn().unwrap()
    }

    fn hand_command(&self, limit: usize) -> Command {
        let mut hand = Command::new(binary("briareus-serena"));
        hand.env("SERVER_MOUNT_PATH", &self.workspace)
            .env("SERENA_STATE_ROOT", self.root.path().join("state"))
            .env("SERENA_MAX_PROCESSES", limit.to_string())
            .env("SERENA_IDLE_SECONDS", "30")
            .env("SERENA_REAP_INTERVAL_SECONDS", "1")
            .env("SERENA_PROJECTS", "[]");
        self.configure_hand_transport(&mut hand);
        hand
    }

    fn configure_hand_transport(&self, hand: &mut Command) {
        hand.env("BRIAREUS_SERVICE_TOKEN", "fixture-only")
            .env("OTEL_BEARER_TOKEN", "fixture-only-telemetry")
            .env("OTEL_ENDPOINT", "")
            // The local provider fixture has no deployed node database.
            .env_remove("DEPLOYMENT_ENVIRONMENT")
            .env_remove("POSTGRES_PASSWORD")
            .env("RUST_MCP_DISCOVERY_ENABLED", "false")
            .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*,localhost:*")
            .env("BIND_HOST", "127.0.0.1")
            .env("PORT", self.port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
    }

    async fn wait_for_hand(&mut self) {
        timeout(Duration::from_secs(10), async {
            loop {
                assert!(
                    self.process.as_mut().unwrap().try_wait().unwrap().is_none(),
                    "Hand exited before readiness"
                );
                if tokio::net::TcpStream::connect(("127.0.0.1", self.port))
                    .await
                    .is_ok()
                {
                    break;
                }
                sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("Hand did not start");
    }

    async fn connect(&self) -> Client {
        timeout(
            Duration::from_secs(20),
            ().serve(StreamableHttpClientTransport::from_uri(format!(
                "http://127.0.0.1:{}/mcp",
                self.port
            ))),
        )
        .await
        .unwrap()
        .unwrap()
    }

    async fn stop(&mut self) {
        let Some(mut child) = self.process.take() else {
            return;
        };
        // SAFETY: this PID belongs to our owned, unreaped Hand child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "Hand shutdown: {status}");
                return;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("Hand did not shut down gracefully");
            }
            sleep(Duration::from_millis(25)).await;
        }
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

fn stop_owned_child(mut child: Child) {
    // SAFETY: this PID belongs to our owned, unreaped child.
    let _ = unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    for _ in 0..250 {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = self.process.take() {
            stop_owned_child(child);
        }
        if let Some(child) = self.engine_process.take() {
            stop_owned_child(child);
        }
    }
}

async fn call(client: &Client, name: &str, args: Value) -> CallToolResult {
    let request = CallToolRequestParams::new(name.to_owned())
        .with_arguments(args.as_object().unwrap().clone());
    let response = timeout(Duration::from_secs(80), client.call_tool_once(request))
        .await
        .unwrap()
        .unwrap();
    match response {
        CallToolResponse::Complete(result) => result,
        _ => panic!("unexpected interactive response"),
    }
}
fn content(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| {
            let value = serde_json::to_value(block).unwrap();
            value["text"].as_str().map(str::to_owned)
        })
        .collect::<Vec<_>>()
        .join("\n")
}
async fn success(client: &Client, name: &str, args: Value) -> CallToolResult {
    let result = call(client, name, args).await;
    assert_ne!(result.is_error, Some(true), "{name}: {}", content(&result));
    result
}
async fn denied(client: &Client, name: &str, args: Value, expected: &str) {
    let result = call(client, name, args).await;
    assert_eq!(result.is_error, Some(true), "{name}: {}", content(&result));
    assert!(
        content(&result).contains(expected),
        "{name}: {}",
        content(&result)
    );
}
async fn register(client: &Client, id: &str, folder: &Path) {
    success(
        client,
        "register_project",
        json!({"project_id":id,"folder":folder}),
    )
    .await;
}
async fn marker(client: &Client, id: &str) -> Value {
    success(client, "marker", json!({"project_id":id}))
        .await
        .structured_content
        .unwrap()
}
async fn states(client: &Client) -> Value {
    let reply = success(client, "list_projects", json!({})).await;
    let text_value: Value = serde_json::from_str(&content(&reply)).unwrap();
    let result = reply.structured_content.unwrap();
    assert_eq!(text_value, result["result"]);
    let entries = result["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["project"]["project_id"].as_str().unwrap().to_owned(),
                p.clone(),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    Value::Object(entries)
}
async fn wait_for_file(path: &Path) {
    timeout(Duration::from_secs(10), async {
        while !path.exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
fn running(pid: u64) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| s.rsplit_once(") ").map(|(_, rest)| !rest.starts_with("Z ")))
        .unwrap_or(false)
}

#[tokio::test]
async fn catalog_registry_paths_restart() {
    let mut fixture = Fixture::new(2).await;
    let client = fixture.connect().await;
    assert_fixture_catalog(&client).await;
    register(&client, "alpha", &fixture.folder("alpha")).await;
    register(&client, "beta", &fixture.folder("beta")).await;
    assert_invalid_project_registrations(&client, &fixture).await;
    assert_active_project_identity(&client, &fixture).await;
    drop(client);
    restart_fixture_hand(&mut fixture).await;
    let client = fixture.connect().await;
    assert_restored_projects(&client, &fixture).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_fixture_catalog(client: &Client) {
    let tools = client.list_all_tools().await.unwrap();
    assert!(
        !tools
            .iter()
            .any(|t| ["execute_shell_command", "activate_project"].contains(&t.name.as_ref()))
    );
    let registration = tools.iter().find(|t| t.name == "register_project").unwrap();
    let schema = serde_json::to_value(registration).unwrap();
    assert_eq!(schema["title"], "Register Project");
    assert_eq!(
        schema["outputSchema"]["required"],
        json!(["project", "state"])
    );
    assert_fixture_listing_schema(&tools);
    assert_fixture_catalog_denials(client).await;
}

fn assert_fixture_listing_schema(tools: &[rmcp::model::Tool]) {
    let listing = tools.iter().find(|t| t.name == "list_projects").unwrap();
    let schema = serde_json::to_value(listing).unwrap();
    assert_eq!(
        schema["outputSchema"]["properties"]["result"]["type"],
        "array"
    );
    assert_eq!(schema["outputSchema"]["x-fastmcp-wrap-result"], true);
    let marker_tool = tools.iter().find(|t| t.name == "marker").unwrap();
    assert_eq!(marker_tool.input_schema["required"], json!(["project_id"]));
}

async fn assert_fixture_catalog_denials(client: &Client) {
    denied(
        client,
        "execute_shell_command",
        json!({"project_id":"alpha"}),
        "unknown tool",
    )
    .await;
    denied(
        client,
        "marker",
        json!({"project_id":"alpha"}),
        "Register the Server project",
    )
    .await;
}

async fn assert_invalid_project_registrations(client: &Client, fixture: &Fixture) {
    denied(
        client,
        "register_project",
        json!({"project_id":"alias","folder":fixture.folder("alpha")}),
        "already registered",
    )
    .await;
    denied(
        client,
        "register_project",
        json!({"project_id":"escape","folder":"/"}),
        "inside Server workspace",
    )
    .await;
    assert_symlink_project_rejected(client, fixture).await;
}

async fn assert_symlink_project_rejected(client: &Client, fixture: &Fixture) {
    std::os::unix::fs::symlink("/", fixture.folder("escape")).unwrap();
    denied(
        client,
        "register_project",
        json!({"project_id":"escape","folder":fixture.folder("escape")}),
        "inside Server workspace",
    )
    .await;
}

async fn assert_active_project_identity(client: &Client, fixture: &Fixture) {
    let (a, b) = tokio::join!(marker(client, "alpha"), marker(client, "beta"));
    assert_eq!(a["marker"], "alpha");
    assert_eq!(b["marker"], "beta");
    assert_ne!(a["pid"], b["pid"]);
    assert_eq!(marker(client, "alpha").await["pid"], a["pid"]);
    denied(
        client,
        "register_project",
        json!({"project_id":"alpha","folder":fixture.folder("gamma")}),
        "Close the project's process",
    )
    .await;
    let saved: Value =
        serde_json::from_slice(&fs::read(fixture.folder("state/projects.json")).unwrap()).unwrap();
    assert_eq!(saved["projects"].as_array().unwrap().len(), 2);
}

async fn restart_fixture_hand(fixture: &mut Fixture) {
    let engine_pid = fixture.engine_process.as_ref().unwrap().id();
    fixture.stop().await;
    assert!(
        fixture
            .engine_process
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none()
    );
    fixture.start(2, &binary("serena-contract-engine")).await;
    assert_eq!(fixture.engine_process.as_ref().unwrap().id(), engine_pid);
}

async fn assert_restored_projects(client: &Client, fixture: &Fixture) {
    assert!(
        states(client)
            .await
            .as_object()
            .unwrap()
            .values()
            .all(|p| p["state"] == "stopped")
    );
    assert_eq!(marker(client, "beta").await["marker"], "beta");
    success(client, "unregister_project", json!({"project_id":"beta"})).await;
    assert!(fixture.folder("beta/marker.txt").exists());
    assert_eq!(states(client).await.as_object().unwrap().len(), 1);
}

#[tokio::test]
async fn busy_limit_eviction_no_replay() {
    let mut fixture = Fixture::new(1).await;
    let client = fixture.connect().await;
    register(&client, "alpha", &fixture.folder("alpha")).await;
    register(&client, "beta", &fixture.folder("beta")).await;
    assert_busy_releases_only_after_denials(&client, &fixture).await;
    let first = marker(&client, "alpha").await;
    assert_eq!(marker(&client, "beta").await["marker"], "beta");
    assert_eq!(states(&client).await["alpha"]["state"], "stopped");
    assert_ne!(marker(&client, "alpha").await["pid"], first["pid"]);
    assert_interrupted_call_is_not_replayed(&client, &fixture).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_busy_releases_only_after_denials(client: &Client, fixture: &Fixture) {
    let pending = success(client, "wait_for_release", json!({"project_id":"alpha"}));
    tokio::join!(pending, assert_busy_boundary(client, fixture));
}

async fn assert_busy_boundary(client: &Client, fixture: &Fixture) {
    wait_for_file(&fixture.folder("alpha/started")).await;
    assert_eq!(states(client).await["alpha"]["state"], "busy");
    denied(
        client,
        "stop_project",
        json!({"project_id":"alpha"}),
        "active operations",
    )
    .await;
    denied(
        client,
        "marker",
        json!({"project_id":"beta"}),
        "all processes are busy",
    )
    .await;
    fs::write(fixture.folder("alpha/release"), "").unwrap();
}

async fn assert_interrupted_call_is_not_replayed(client: &Client, fixture: &Fixture) {
    denied(
        client,
        "interrupt",
        json!({"project_id":"alpha"}),
        "no retry was attempted",
    )
    .await;
    assert_eq!(
        fs::read_to_string(fixture.folder("alpha/interrupt-count")).unwrap(),
        "1\n"
    );
    assert_eq!(marker(client, "alpha").await["marker"], "alpha");
    assert_eq!(
        fs::read_to_string(fixture.folder("alpha/interrupt-count")).unwrap(),
        "1\n"
    );
}

#[tokio::test]
async fn upstream_errors_and_descendant_shutdown() {
    let mut fixture = Fixture::new(2).await;
    let client = fixture.connect().await;
    register(&client, "alpha", &fixture.folder("alpha")).await;
    assert_single_edit_error_cases(&client).await;
    assert_multi_edit_case_outcomes(&client).await;
    assert_project_descendant_shutdown(&client).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_single_edit_error_cases(client: &Client) {
    for (scenario, expected) in [
        ("missing", "No matches"),
        ("ambiguous", "Expression matches"),
        ("ambiguous_current", "ValueError: Expression matches"),
        ("failure", "backend process crashed"),
    ] {
        denied(
            client,
            "replace_content",
            json!({"project_id":"alpha","scenario":scenario}),
            expected,
        )
        .await;
    }
}

async fn assert_multi_edit_case_outcomes(client: &Client) {
    for (scenario, expected) in [
        ("count_mismatch", "NO changes were applied"),
        ("failure", "writing failed"),
    ] {
        denied(
            client,
            "replace_in_files",
            json!({"project_id":"alpha","scenario":scenario}),
            expected,
        )
        .await;
    }
    assert_mock_edit_successes(client).await;
}

async fn assert_mock_edit_successes(client: &Client) {
    for name in ["replace_content", "replace_in_files"] {
        success(
            client,
            name,
            json!({"project_id":"alpha","scenario":"normal"}),
        )
        .await;
    }
}

async fn assert_project_descendant_shutdown(client: &Client) {
    let result = success(client, "spawn_descendant", json!({"project_id":"alpha"})).await;
    let pid = result.structured_content.unwrap()["pid"].as_u64().unwrap();
    assert!(running(pid));
    success(client, "stop_project", json!({"project_id":"alpha"})).await;
    timeout(Duration::from_secs(5), async {
        while running(pid) {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("language-server descendant survived project stop");
    assert_eq!(states(client).await["alpha"]["state"], "stopped");
}

#[tokio::test]
async fn unlimited_sessions_idle_reaping_and_moved_folder() {
    let mut fixture = Fixture::new(0).await;
    let client = fixture.connect().await;
    for id in ["alpha", "beta", "gamma"] {
        register(&client, id, &fixture.folder(id)).await;
    }
    assert_unlimited_sessions_active(&client).await;
    wait_for_idle_reaping(&client).await;
    assert_moved_project_stays_scoped(&client, &fixture).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_unlimited_sessions_active(client: &Client) {
    let (a, b, c) = tokio::join!(
        marker(client, "alpha"),
        marker(client, "beta"),
        marker(client, "gamma")
    );
    assert_eq!(a["marker"], "alpha");
    assert_eq!(b["marker"], "beta");
    assert_eq!(c["marker"], "gamma");
    assert!(
        states(client)
            .await
            .as_object()
            .unwrap()
            .values()
            .all(|p| p["state"] == "running")
    );
}

async fn wait_for_idle_reaping(client: &Client) {
    timeout(Duration::from_secs(36), async {
        loop {
            if states(client)
                .await
                .as_object()
                .unwrap()
                .values()
                .all(|p| p["state"] == "stopped")
            {
                break;
            }
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("idle reaper failed");
}

async fn assert_moved_project_stays_scoped(client: &Client, fixture: &Fixture) {
    fs::rename(fixture.folder("beta"), fixture.folder("moved-beta")).unwrap();
    register(client, "moved-beta", &fixture.folder("moved-beta")).await;
    assert_eq!(marker(client, "moved-beta").await["marker"], "beta");
    denied(
        client,
        "marker",
        json!({"project_id":"beta"}),
        "inside Server workspace",
    )
    .await;
}

#[tokio::test]
async fn engine_restart_refreshes_catalog_and_preserves_registry() {
    let mut fixture = Fixture::new(2).await;
    let client = fixture.connect().await;
    register(&client, "alpha", &fixture.folder("alpha")).await;
    let first = marker(&client, "alpha").await;
    restart_engine_and_check_hand(&client, &mut fixture).await;
    assert!(
        client
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|t| t.name == "marker")
    );
    assert_eq!(marker(&client, "alpha").await["marker"], "alpha");
    assert_ne!(marker(&client, "alpha").await["pid"], first["pid"]);
    drop(client);
    fixture.stop().await;
}

async fn restart_engine_and_check_hand(client: &Client, fixture: &mut Fixture) {
    let hand_pid = fixture.process.as_ref().unwrap().id();
    let engine = fixture.engine_process.take().unwrap();
    tokio::task::spawn_blocking(move || stop_owned_child(engine))
        .await
        .unwrap();
    assert!(
        client.list_all_tools().await.is_err(),
        "stale catalog survived engine loss"
    );
    assert_eq!(states(client).await["alpha"]["state"], "stopped");
    fixture
        .start_engine(2, &binary("serena-contract-engine"))
        .await;
    assert_eq!(fixture.process.as_ref().unwrap().id(), hand_pid);
}

fn file(root: &Path, relative: &str, body: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn create_rust_fixture_project(root: &Path) {
    file(
        root,
        ".serena/project.yml",
        "project_name: fixture-rust\nlanguage_servers: [rust]\n",
    );
    file(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"libcrate\", \"appcrate\"]\nresolver = \"2\"\n",
    );
    create_fixture_library(root);
    create_fixture_app(root);
}

fn create_fixture_library(root: &Path) {
    file(
        root,
        "libcrate/Cargo.toml",
        "[package]\nname = \"fixture_lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    file(
        root,
        "libcrate/src/lib.rs",
        "pub fn shared_value() -> u32 { 41 }\n",
    );
}

fn create_fixture_app(root: &Path) {
    file(
        root,
        "appcrate/Cargo.toml",
        "[package]\nname = \"fixture_app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nfixture_lib = { path = \"../libcrate\" }\n",
    );
    file(
        root,
        "appcrate/src/main.rs",
        "use fixture_lib::shared_value;\nfn main() { assert_eq!(shared_value(), 41); }\n",
    );
}

fn create_python_fixture_project(root: &Path) {
    file(
        root,
        ".serena/project.yml",
        "project_name: fixture-python\nlanguage_servers: [python]\n",
    );
    file(
        root,
        "sample.py",
        "def python_fixture_value():\n    return 42\n",
    );
}

async fn assert_scoped_upstream_catalog(client: &Client) {
    let tools = client.list_all_tools().await.unwrap();
    assert_required_project_scopes(&tools);
    let mut names: Vec<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(names, EXPECTED_REAL_TOOL_NAMES);
    eprintln!("real upstream: {} scoped tools", tools.len());
}

const EXPECTED_REAL_TOOL_NAMES: &[&str] = &[
    "create_text_file",
    "delete_memory",
    "edit_memory",
    "find_declaration",
    "find_file",
    "find_implementations",
    "find_referencing_symbols",
    "find_symbol",
    "get_current_config",
    "get_diagnostics_for_file",
    "get_help",
    "get_symbols_overview",
    "initial_instructions",
    "insert_after_symbol",
    "insert_before_symbol",
    "list_dir",
    "list_memories",
    "list_projects",
    "onboarding",
    "read_file",
    "read_memory",
    "register_project",
    "rename_memory",
    "rename_symbol",
    "replace_content",
    "replace_in_files",
    "replace_symbol_body",
    "safe_delete_symbol",
    "search_for_pattern",
    "stop_project",
    "unregister_project",
    "write_memory",
];

fn assert_required_project_scopes(tools: &[rmcp::model::Tool]) {
    for name in [
        "get_symbols_overview",
        "find_symbol",
        "find_referencing_symbols",
        "replace_content",
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .expect("upstream tool missing");
        assert!(
            tool.input_schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("project_id"))
        );
    }
    assert_hidden_upstream_tools(tools);
}

fn assert_hidden_upstream_tools(tools: &[rmcp::model::Tool]) {
    assert!(
        !tools.iter().any(|tool| {
            tool.name == "execute_shell_command" || tool.name == "activate_project"
        })
    );
}

async fn assert_rust_symbol_overview(client: &Client) {
    let symbols = success(
        client,
        "get_symbols_overview",
        json!({"project_id":"alpha","relative_path":"libcrate/src/lib.rs"}),
    )
    .await;
    assert!(
        content(&symbols).contains("shared_value"),
        "{}",
        content(&symbols)
    );
}

async fn assert_cross_crate_references(client: &Client) {
    let mut references = String::new();
    for _ in 0..10 {
        let result = find_fixture_references(client).await;
        references = content(&result);
        if result.is_error != Some(true) && references.contains("appcrate/src/main.rs") {
            break;
        }
        sleep(Duration::from_secs(2)).await;
    }
    assert!(
        references.contains("appcrate/src/main.rs"),
        "cross-crate references: {references}"
    );
}

async fn find_fixture_references(client: &Client) -> CallToolResult {
    call(
        client,
        "find_referencing_symbols",
        json!({
            "project_id":"alpha",
            "name_path":"shared_value",
            "relative_path":"libcrate/src/lib.rs"
        }),
    )
    .await
}

async fn assert_python_symbol_overview(client: &Client) {
    let symbols = success(
        client,
        "get_symbols_overview",
        json!({"project_id":"beta","relative_path":"sample.py"}),
    )
    .await;
    assert!(
        content(&symbols).contains("python_fixture_value"),
        "{}",
        content(&symbols)
    );
}

async fn assert_edit_rejections(client: &Client, rust: &Path) {
    let rejected = call(
        client,
        "replace_content",
        json!({
            "project_id":"alpha","relative_path":"libcrate/src/lib.rs",
            "needle":"41","repl":"99","mode":"literal"
        }),
    )
    .await;
    assert_eq!(rejected.is_error, Some(true), "{}", content(&rejected));
    assert_eq!(
        fs::read_to_string(rust.join("libcrate/src/lib.rs")).unwrap(),
        "pub fn shared_value() -> u32 { 42 }\n"
    );
    assert_guarded_edits_rejected(client, rust).await;
}

async fn assert_guarded_edits_rejected(client: &Client, rust: &Path) {
    file(rust, "guard.txt", "marker\nmarker\n");
    denied(
        client,
        "replace_content",
        json!({"project_id":"alpha","relative_path":"guard.txt","needle":"marker","repl":"changed","mode":"literal"}),
        "Expression matches 2 occurrences",
    ).await;
    denied(
        client,
        "replace_in_files",
        json!({"project_id":"alpha","relative_path":"guard.txt","needle":"marker","repl":"changed","mode":"literal","expected_count":3}),
        "NO changes were applied",
    ).await;
    assert_eq!(
        fs::read_to_string(rust.join("guard.txt")).unwrap(),
        "marker\nmarker\n"
    );
}

async fn assert_rust_edit_contract(client: &Client, rust: &Path) {
    success(
        client,
        "replace_content",
        json!({
            "project_id":"alpha","relative_path":"libcrate/src/lib.rs",
            "needle":"41","repl":"42","mode":"literal"
        }),
    )
    .await;
    assert_eq!(
        fs::read_to_string(rust.join("libcrate/src/lib.rs")).unwrap(),
        "pub fn shared_value() -> u32 { 42 }\n"
    );
    assert_edit_rejections(client, rust).await;
}

async fn stop_fixture_projects(client: &Client) {
    for id in ["alpha", "beta"] {
        success(client, "stop_project", json!({"project_id":id})).await;
        assert_eq!(states(client).await[id]["state"], "stopped");
    }
}

#[tokio::test]
#[ignore = "requires pinned external upstream Serena and operator-provisioned language servers"]
async fn real_upstream_symbols_references_and_edit() {
    let command =
        PathBuf::from(std::env::var_os("SERENA_REAL_COMMAND").expect("SERENA_REAL_COMMAND"));
    assert!(command.is_file());
    let mut fixture = Fixture::with_engine(2, &command).await;
    let rust = fixture.folder("alpha");
    let python = fixture.folder("beta");
    create_rust_fixture_project(&rust);
    create_python_fixture_project(&python);

    let client = fixture.connect().await;
    assert_real_upstream_contract(&client, &rust, &python).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_real_upstream_contract(client: &Client, rust: &Path, python: &Path) {
    assert_scoped_upstream_catalog(client).await;
    register(client, "alpha", rust).await;
    register(client, "beta", python).await;
    assert_rust_symbol_overview(client).await;
    assert_cross_crate_references(client).await;
    assert_python_symbol_overview(client).await;
    assert_rust_edit_contract(client, rust).await;
    stop_fixture_projects(client).await;
    eprintln!(
        "real upstream: Rust symbols, cross-crate references, Pyright, edit and rejection passed"
    );
}
