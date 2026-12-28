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
        Self::configure_scheduler(&mut hand);
        hand
    }

    fn configure_scheduler(hand: &mut Command) {
        if std::env::var("SERENA_TEST_SCHEDULER_PG").as_deref() == Ok("1") {
            assert_eq!(std::env::var("POSTGRES_HOST").unwrap(), "127.0.0.1");
            assert_eq!(
                std::env::var("POSTGRES_DATABASE").unwrap(),
                "briareus_scheduler_test"
            );
            hand.env(
                "POSTGRES_PASSWORD",
                std::env::var("POSTGRES_PASSWORD").unwrap(),
            );
        }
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

#[path = "mcp_contracts/contracts.rs"]
mod contracts;
#[path = "mcp_contracts/upstream.rs"]
mod upstream;
