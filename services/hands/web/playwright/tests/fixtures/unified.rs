use super::*;
use briareus_hand_core::{ServiceIdentity, Telemetry, TelemetryConfig};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_playwright::{
    mcp::Hand,
    session_policy::{Rights, Session, Store},
    sessions::Sessions,
};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt,
    model::*,
    service::{RequestContext, RoleClient, RoleServer, RunningService},
    transport::StreamableHttpClientTransport,
};

#[derive(Default)]
struct UpstreamState {
    tabs: Vec<(String, String)>,
    selected: usize,
    calls: Vec<(String, Value)>,
    input: String,
    clicked: String,
    reject_click: bool,
    drift_on_select: bool,
    stall_next_list: bool,
}
impl UpstreamState {
    fn tabs_reply(&self) -> CallToolResult {
        let lines = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, (title, url))| {
                format!(
                    "- {i}: {}[{title}]({url})",
                    if i == self.selected { "(current) " } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        CallToolResult::success(vec![ContentBlock::text(format!("### Result\n{lines}"))])
    }

    fn select_tab(&mut self, args: &Value) -> std::result::Result<(), ErrorData> {
        let index = args["index"].as_u64().unwrap() as usize;
        if self.drift_on_select {
            self.drift_on_select = false;
            self.tabs
                .insert(0, ("Intruder".into(), "https://drift.example/".into()));
        }
        if index >= self.tabs.len() {
            return Err(ErrorData::invalid_params("invalid fixture index", None));
        }
        self.selected = index;
        Ok(())
    }

    fn apply_tab_action(&mut self, args: &Value) -> std::result::Result<(), ErrorData> {
        match args["action"].as_str().unwrap_or("") {
            "list" => {}
            "select" => self.select_tab(args)?,
            "new" => {
                let url = args["url"].as_str().unwrap().to_owned();
                self.tabs.push(("New fixture".into(), url));
                self.selected = self.tabs.len() - 1;
            }
            "close" => {
                let index = args["index"].as_u64().unwrap() as usize;
                self.tabs.remove(index);
                self.selected = 0;
            }
            _ => return Err(ErrorData::invalid_params("invalid fixture action", None)),
        }
        Ok(())
    }

    fn snapshot(&self) -> CallToolResult {
        CallToolResult::success(vec![ContentBlock::text(format!(
            "### Page\n- Page URL: {}\n### Snapshot\n```yaml\n- generic [ref=e1]:\n  - textbox \"Value\" [ref=e2]: {}\n  - button \"Apply\" [ref=e3]\n  - paragraph [ref=e4]: {}\n```",
            self.tabs[self.selected].1, self.input, self.clicked,
        ))])
    }

    fn navigate(&mut self, url: &str) -> CallToolResult {
        self.tabs[self.selected].1 = url.into();
        CallToolResult::success(vec![ContentBlock::text("navigated")])
    }

    fn click(&mut self, args: &Value) -> CallToolResult {
        assert_eq!(args["target"], "e3");
        if self.reject_click {
            CallToolResult::error(vec![ContentBlock::text("fixture upstream action rejected")])
        } else {
            self.clicked = self.input.clone();
            CallToolResult::success(vec![ContentBlock::text("clicked")])
        }
    }

    fn passthrough_reply(name: &str) -> Option<CallToolResult> {
        let text = match name {
            "browser_evaluate" => "### Result\ntrue\n### Ran Playwright code",
            "browser_press_key" | "browser_select_option" | "browser_hover" => "action",
            "browser_take_screenshot" => "remote output path only",
            _ => return None,
        };
        Some(CallToolResult::success(vec![ContentBlock::text(text)]))
    }

    fn tool_result(
        &mut self,
        name: &str,
        args: &Value,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        Ok(match name {
            "browser_tabs" => {
                self.apply_tab_action(args)?;
                self.tabs_reply()
            }
            "browser_navigate" => self.navigate(args["url"].as_str().unwrap()),
            "browser_navigate_back" => self.navigate_back(),
            "browser_snapshot" => self.snapshot(),
            "browser_type" => self.type_text(args),
            "browser_click" => self.click(args),
            _ => Self::passthrough_reply(name)
                .ok_or_else(|| ErrorData::invalid_params("unexpected fixture tool", None))?,
        })
    }

    fn navigate_back(&mut self) -> CallToolResult {
        self.tabs[self.selected].1 = "https://back.example/".into();
        CallToolResult::success(vec![ContentBlock::text("back")])
    }

    fn type_text(&mut self, args: &Value) -> CallToolResult {
        assert_eq!(args["target"], "e2");
        self.input = args["text"].as_str().unwrap().into();
        CallToolResult::success(vec![ContentBlock::text("filled")])
    }
}
#[derive(Clone)]
struct Upstream(Arc<Mutex<UpstreamState>>);
const UPSTREAM_TOOL_NAMES: &[&str] = &[
    "browser_tabs",
    "browser_navigate",
    "browser_snapshot",
    "browser_click",
    "browser_type",
    "browser_evaluate",
    "browser_press_key",
    "browser_select_option",
    "browser_navigate_back",
    "browser_take_screenshot",
    "browser_hover",
    "browser_run_code_unsafe",
    "future_unknown_tool",
];

fn upstream_tool_catalog() -> Vec<Tool> {
    serde_json::from_value(json!(UPSTREAM_TOOL_NAMES.iter().map(|name| json!({
        "name":name,"inputSchema":{"type":"object","properties":{},"additionalProperties":true}
    })).collect::<Vec<_>>()))
    .unwrap()
}

impl Upstream {
    fn stalled_inventory(&self, request: &CallToolRequestParams) -> bool {
        request.name == "browser_tabs"
            && request
                .arguments
                .as_ref()
                .and_then(|args| args.get("action"))
                .and_then(Value::as_str)
                == Some("list")
            && std::mem::take(&mut self.0.lock().unwrap().stall_next_list)
    }
}

impl ServerHandler for Upstream {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("official-playwright-fixture", "1"))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(upstream_tool_catalog()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        if self.stalled_inventory(&request) {
            tokio::time::sleep(Duration::from_secs(6)).await;
        }
        let mut state = self.0.lock().unwrap();
        let name = request.name.to_string();
        let args = Value::Object(request.arguments.unwrap_or_default());
        state.calls.push((name.clone(), args.clone()));
        let response = state.tool_result(&name, &args)?;
        Ok(CallToolResponse::Complete(response))
    }
}

const SESSION: &str = "bs_unified_fixture";
struct Harness {
    _root: tempfile::TempDir,
    native: Fixture,
    browser: Browser,
    sessions: Sessions,
    upstream: Arc<Mutex<UpstreamState>>,
    upstream_task: tokio::task::JoinHandle<()>,
    hand_task: tokio::task::JoinHandle<()>,
    url: String,
}

fn upstream_state() -> Arc<Mutex<UpstreamState>> {
    Arc::new(Mutex::new(UpstreamState {
        tabs: vec![
            ("First".into(), "https://one.example/".into()),
            ("Second".into(), "https://two.example/".into()),
        ],
        ..Default::default()
    }))
}

async fn start_upstream() -> (
    Arc<Mutex<UpstreamState>>,
    String,
    tokio::task::JoinHandle<()>,
) {
    let state = upstream_state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = private_mcp_router(
        Upstream(state.clone()),
        ServiceIdentity::new("playwright", "Upstream fixture", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (state, url, task)
}

fn named_fixture_session() -> Session {
    Session {
        id: SESSION.into(),
        label: "Fixture".into(),
        rights: Rights::default(),
        auto_connect: true,
        connection_armed: false,
        tabs: vec![],
    }
}

async fn new_unified_store(url: String) -> Store {
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
        .execute(&pool).await.unwrap();
    let config = briareus_playwright::session_policy::Configuration::default();
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind(serde_json::to_string(&config).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    let store = Store::Sqlite(pool);
    let mut config = store.read().await.unwrap();
    config.external_mcp_url = url;
    config.sessions.push(named_fixture_session());
    store.replace(config).await.unwrap();
    store
}

fn unified_telemetry() -> Telemetry {
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-playwright".into(),
        scope: "playwright".into(),
        namespace: "test".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

async fn start_hand(browser: Browser, sessions: Sessions) -> (String, tokio::task::JoinHandle<()>) {
    let app = private_mcp_router(
        Hand {
            browser,
            sessions: Some(sessions),
            telemetry: unified_telemetry(),
            user_guidance: None,
        },
        ServiceIdentity::new("playwright", "Playwright", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

impl Harness {
    async fn new() -> Self {
        let (upstream, upurl, upstream_task) = start_upstream().await;
        let native = Fixture::new().await;
        let (root, browser) = browser_fixture(&native);
        let store = new_unified_store(upurl).await;
        let sessions = Sessions::new(store);
        let (url, hand_task) = start_hand(browser.clone(), sessions.clone()).await;
        Self {
            _root: root,
            native,
            browser,
            sessions,
            upstream,
            upstream_task,
            hand_task,
            url,
        }
    }

    async fn client(&self) -> RunningService<RoleClient, ()> {
        ().serve(StreamableHttpClientTransport::from_uri(self.url.clone()))
            .await
            .unwrap()
    }

    async fn ready(&self, client: &RunningService<RoleClient, ()>) {
        call(client, "browser_connect", json!({"session_id":SESSION})).await;
        tokio::time::timeout(Duration::from_secs(7), async {
            loop {
                let status = ok(client, "browser_status", json!({"mode":"external"})).await;
                assert_eq!(status["mode"], "external");
                if status["connecting"] == false {
                    assert_eq!(status["browser_ready"], true, "{status}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.upstream_task.abort();
        self.hand_task.abort();
    }
}

fn named_route_arguments(name: &str, mut args: Value) -> Value {
    let map = args.as_object_mut().unwrap();
    let external = map.get("mode") == Some(&json!("external"))
        || map
            .get("page_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id.starts_with("ext_"))
        || matches!(name, "browser_connect" | "browser_disconnect");
    if external {
        if map.get("mode") == Some(&json!("external")) {
            map.remove("mode");
        }
        map.insert("session_id".into(), json!(SESSION));
    }
    args
}

async fn call(c: &RunningService<RoleClient, ()>, name: &str, args: Value) -> CallToolResult {
    let args = named_route_arguments(name, args);
    c.peer()
        .call_tool(
            CallToolRequestParams::new(name.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap()
}

async fn ok(c: &RunningService<RoleClient, ()>, name: &str, args: Value) -> Value {
    let r = call(c, name, args).await;
    assert_ne!(r.is_error, Some(true), "{name}: {r:?}");
    r.structured_content.unwrap()
}

async fn error(c: &RunningService<RoleClient, ()>, name: &str, args: Value) -> CallToolResult {
    let r = call(c, name, args.clone()).await;
    if r.is_error != Some(true) {
        eprintln!("Expected error from {name}: args={args:?}, reply={r:?}");
    }
    assert_eq!(r.is_error, Some(true), "{name}: {r:?}");
    r
}

fn ref_for(s: &Value, name: &str) -> String {
    s["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn action_count(h: &Harness, name: &str) -> usize {
    h.upstream
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|(n, _)| n == name)
        .count()
}

type Client = RunningService<RoleClient, ()>;

#[path = "unified/catalog.rs"]
mod catalog;
#[path = "unified/navigation.rs"]
mod navigation;
