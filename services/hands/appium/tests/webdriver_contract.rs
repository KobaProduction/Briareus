//! Isolated HTTP W3C/Appium endpoint fixture; no real phone, AVD or Xcode.
use appium_test_helpers::Fixture;
use briareus_appium::{
    Error,
    engine::HttpFactory,
    profiles::{FindStrategy, Operation, Profiles},
    sessions::Sessions,
};
use serde_json::json;
use std::sync::Arc;

mod appium_test_helpers {
    use axum::{
        Json, Router,
        body::{Body, to_bytes},
        extract::State,
        http::{Method, Request, StatusCode},
        routing::any,
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use rmcp::transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct FixtureState {
        pub calls: Mutex<Vec<(String, String, Value)>>,
    }
    pub struct Fixture {
        pub state: Arc<FixtureState>,
        pub url: String,
        task: tokio::task::JoinHandle<()>,
    }
    impl Fixture {
        pub async fn new() -> Self {
            let state = Arc::new(FixtureState::default());
            let app = Router::new()
                .fallback(any(handle))
                .with_state(state.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Self { state, url, task }
        }
        pub fn calls(&self) -> Vec<(String, String, Value)> {
            self.state.calls.lock().unwrap().clone()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    async fn parse_request(request: Request<Body>) -> (Method, String, Value) {
        let method = request.method().clone();
        let path = request.uri().path().to_owned();
        let input = to_bytes(request.into_body(), 8192).await.unwrap();
        let value: Value = if input.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&input).unwrap()
        };
        (method, path, value)
    }

    fn record_call(state: &FixtureState, method: &Method, path: &str, value: &Value) {
        state
            .calls
            .lock()
            .unwrap()
            .push((method.to_string(), path.to_owned(), value.clone()));
    }

    fn session_reply(value: &Value) -> Value {
        let capabilities = &value["capabilities"]["alwaysMatch"];
        assert_eq!(value["capabilities"]["firstMatch"], json!([{}]));
        assert_common_capabilities(capabilities);
        assert_platform_capabilities(capabilities);
        json!({"value":{"sessionId":"fixture-sess-1","capabilities":capabilities}})
    }

    fn assert_common_capabilities(capabilities: &Value) {
        assert_eq!(capabilities["appium:noReset"], true);
        assert_eq!(capabilities["appium:fullReset"], false);
        assert_eq!(capabilities["appium:newCommandTimeout"], 1800);
        assert!(capabilities.get("appium:app").is_none());
    }

    fn assert_platform_capabilities(capabilities: &Value) {
        match capabilities["platformName"].as_str() {
            Some("Android") => assert_android_capabilities(capabilities),
            Some("iOS") => assert_ios_capabilities(capabilities),
            _ => panic!("unexpected WebDriver platform"),
        }
    }

    fn assert_android_capabilities(capabilities: &Value) {
        assert_eq!(capabilities["appium:automationName"], "UiAutomator2");
        assert_eq!(capabilities["appium:udid"], "emulator-5554");
        assert_eq!(capabilities["appium:deviceName"], "Android fixture");
        assert_eq!(capabilities["appium:appPackage"], "org.example.fixture");
        assert_eq!(capabilities["appium:appActivity"], ".Main");
        assert_eq!(
            capabilities["appium:uiautomator2ServerLaunchTimeout"],
            120_000
        );
        assert!(capabilities.get("appium:bundleId").is_none());
    }

    fn assert_ios_capabilities(capabilities: &Value) {
        assert_eq!(capabilities["appium:automationName"], "XCUITest");
        assert_eq!(capabilities["appium:udid"], "sim-1");
        assert_eq!(capabilities["appium:deviceName"], "iOS fixture");
        assert_eq!(capabilities["appium:bundleId"], "org.example.fixture");
        assert!(capabilities.get("appium:appPackage").is_none());
        assert!(capabilities.get("appium:appActivity").is_none());
        assert!(
            capabilities
                .get("appium:uiautomator2ServerLaunchTimeout")
                .is_none()
        );
    }

    fn screenshot_reply() -> Value {
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL+nAAAAABJRU5ErkJggg==";
        json!({"value":STANDARD.encode(STANDARD.decode(png).unwrap())})
    }

    fn fixture_reply(method: &Method, path: &str, value: &Value) -> Value {
        match (method.as_str(), path) {
            ("POST", "/session") => session_reply(value),
            ("GET", "/session/fixture-sess-1/source") => {
                json!({"value":"<hierarchy><button text=\"Click\"/></hierarchy>"})
            }
            ("GET", "/session/fixture-sess-1/screenshot") => screenshot_reply(),
            ("POST", "/session/fixture-sess-1/element") => {
                assert_eq!(value["using"], "accessibility id");
                assert_eq!(value["value"], "btn");
                json!({"value":{"element-6066-11e4-a52e-4f735466cecf":"fixture-button-1"}})
            }
            ("POST", "/session/fixture-sess-1/element/fixture-button-1/click")
            | ("POST", "/session/fixture-sess-1/back")
            | ("DELETE", "/session/fixture-sess-1") => json!({"value":null}),
            _ => panic!("unexpected native W3C request: {} {path}", method),
        }
    }

    async fn handle(
        State(state): State<Arc<FixtureState>>,
        request: Request<Body>,
    ) -> (StatusCode, Json<Value>) {
        let (method, path, value) = parse_request(request).await;
        record_call(&state, &method, &path, &value);
        let path = path.trim_start_matches("/wd/hub");
        (StatusCode::OK, Json(fixture_reply(&method, path, &value)))
    }

    pub type McpClient = rmcp::service::RunningService<rmcp::RoleClient, ()>;

    pub async fn connect_client(url: &str) -> McpClient {
        use rmcp::ServiceExt;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let transport = StreamableHttpClientTransport::with_client(
            http,
            StreamableHttpClientTransportConfig::with_uri(url.to_owned())
                .reinit_on_expired_session(false),
        );
        ().serve(transport).await.unwrap()
    }

    pub async fn close_client(client: &mut McpClient) {
        let closed = client
            .close_with_timeout(std::time::Duration::from_secs(2))
            .await
            .unwrap();
        assert!(closed.is_some(), "MCP client shutdown timed out");
    }
}

fn profiles(android: &Fixture, ios: &Fixture) -> Profiles {
    Profiles::parse(&json!([
        {"id":"avd","platform":"android","server_url":android.url,
         "device_id":"emulator-5554","device_name":"Android fixture","app_id":"org.example.fixture","activity":".Main"},
        {"id":"sim","platform":"ios","server_url":format!("{}/wd/hub",ios.url),
         "device_id":"sim-1","device_name":"iOS fixture","app_id":"org.example.fixture"}
    ]).to_string()).unwrap()
}

async fn call_tool(
    client: &mut appium_test_helpers::McpClient,
    name: &'static str,
    arguments: serde_json::Value,
) -> rmcp::model::CallToolResult {
    let params = rmcp::model::CallToolRequestParams::new(name)
        .with_arguments(arguments.as_object().unwrap().clone());
    client.call_tool(params).await.unwrap()
}

async fn assert_page_source(
    sessions: &Sessions<briareus_appium::engine::HttpFactory>,
    lease_id: &str,
    profile_id: &str,
) {
    let result = sessions
        .operate(lease_id, profile_id, &Operation::Hierarchy {})
        .await
        .unwrap();
    assert_eq!(
        result.structured_content.unwrap()["xml"],
        "<hierarchy><button text=\"Click\"/></hierarchy>"
    );
}

async fn assert_screenshot(
    sessions: &Sessions<briareus_appium::engine::HttpFactory>,
    lease_id: &str,
    profile_id: &str,
) {
    let image = sessions
        .operate(lease_id, profile_id, &Operation::Screenshot {})
        .await
        .unwrap();
    let rendered = serde_json::to_value(image).unwrap();
    assert_eq!(rendered["content"][0]["type"], "image");
    assert_eq!(rendered["content"][0]["mimeType"], "image/png");
}

async fn find_element_id(
    sessions: &Sessions<briareus_appium::engine::HttpFactory>,
    lease_id: &str,
    profile_id: &str,
) -> String {
    let found = sessions
        .operate(
            lease_id,
            profile_id,
            &Operation::Find {
                strategy: FindStrategy::AccessibilityId,
                selector: "btn".into(),
            },
        )
        .await
        .unwrap();
    found.structured_content.unwrap()["elementId"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn tap_element(
    sessions: &Sessions<briareus_appium::engine::HttpFactory>,
    lease_id: &str,
    profile_id: &str,
    element_id: String,
) {
    let tapped = sessions
        .operate(lease_id, profile_id, &Operation::Tap { element_id })
        .await
        .unwrap();
    assert_eq!(tapped.structured_content.unwrap()["tapped"], true);
}

async fn find_and_tap_element(
    sessions: &Sessions<briareus_appium::engine::HttpFactory>,
    lease_id: &str,
    profile_id: &str,
) {
    let element_id = find_element_id(sessions, lease_id, profile_id).await;
    tap_element(sessions, lease_id, profile_id, element_id).await;
}

async fn exercise_device_session(
    sessions: &Sessions<briareus_appium::engine::HttpFactory>,
    lease_id: &str,
    profile_id: &str,
) {
    assert_page_source(sessions, lease_id, profile_id).await;
    assert_screenshot(sessions, lease_id, profile_id).await;
    find_and_tap_element(sessions, lease_id, profile_id).await;
    let back = sessions
        .operate(lease_id, profile_id, &Operation::Back {})
        .await
        .unwrap();
    assert!(back.structured_content.is_some());
    sessions.close(lease_id, profile_id).await.unwrap();
}

fn assert_native_http_routes(android: &Fixture, ios: &Fixture) {
    let android_calls = android.calls();
    let ios_calls = ios.calls();
    assert_eq!(android_calls.len(), 7);
    assert_eq!(ios_calls.len(), 7);
    assert_eq!(android_calls[0].0, "POST");
    assert_eq!(android_calls[0].1, "/session");
    assert_eq!(ios_calls[0].1, "/wd/hub/session");
    assert_eq!(
        ios_calls.last().unwrap().1,
        "/wd/hub/session/fixture-sess-1"
    );
    assert_eq!(android_calls.last().unwrap().0, "DELETE");
}

async fn run_native_webdriver_contract() {
    let android = Fixture::new().await;
    let ios = Fixture::new().await;
    let sessions = Sessions::new(profiles(&android, &ios), HttpFactory);
    sessions.create("lease-a", "avd").await.unwrap();
    sessions.create("lease-b", "sim").await.unwrap();
    assert_eq!(sessions.create("lease-b", "avd").await, Err(Error::Busy));
    assert_eq!(
        sessions
            .operate("lease-b", "avd", &Operation::Hierarchy {})
            .await
            .unwrap_err(),
        Error::NotOwned
    );
    exercise_device_session(&sessions, "lease-a", "avd").await;
    exercise_device_session(&sessions, "lease-b", "sim").await;
    assert_native_http_routes(&android, &ios);
    sessions.create("lease-b", "avd").await.unwrap();
    sessions.close("lease-b", "avd").await.unwrap();
}

struct McpFixture {
    android: Fixture,
    _ios: Fixture,
    server: tokio::task::JoinHandle<()>,
    first: appium_test_helpers::McpClient,
    second: appium_test_helpers::McpClient,
}

fn appium_mcp_router(android: &Fixture, ios: &Fixture) -> axum::Router {
    use briareus_appium::mcp::Mobile;
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_service_discovery_rs::ServiceIdentity;
    let handler = Mobile::new(Sessions::new(profiles(android, ios), HttpFactory));
    private_mcp_router(
        handler,
        ServiceIdentity::new("appium", "Appium", "virtualization").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
}

impl McpFixture {
    async fn start() -> Self {
        let android = Fixture::new().await;
        let ios = Fixture::new().await;
        let (url, server) = serve_router(appium_mcp_router(&android, &ios)).await;
        let first = appium_test_helpers::connect_client(&url).await;
        let second = appium_test_helpers::connect_client(&url).await;
        Self {
            android,
            _ios: ios,
            server,
            first,
            second,
        }
    }

    async fn assert_tool_catalog_and_target_rejection(&mut self) {
        let tools = self.first.peer().list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 9);
        assert!(tools.iter().any(|tool| tool.name == "get_help"));
        let rejected = call_tool(
            &mut self.first,
            "create_mobile_session",
            json!({"profile_id":"avd","remoteServerUrl":"http://unauthorized.invalid:4723"}),
        )
        .await;
        assert_eq!(rejected.is_error, Some(true));
    }

    async fn create_first_lease(&mut self) -> String {
        let created = call_tool(
            &mut self.first,
            "create_mobile_session",
            json!({"profile_id":"avd"}),
        )
        .await;
        assert_eq!(
            created.structured_content.as_ref().unwrap()["created"],
            true
        );
        created.structured_content.unwrap()["lease_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn assert_foreign_lease_denied(&mut self) {
        let denied = call_tool(
            &mut self.second,
            "get_mobile_ui",
            json!({
                "profile_id":"avd","lease_id":uuid::Uuid::new_v4().to_string()
            }),
        )
        .await;
        assert_eq!(denied.is_error, Some(true));
    }

    async fn close_first_connection(&mut self) {
        appium_test_helpers::close_client(&mut self.first).await;
    }

    async fn assert_lease_survives_connection_close(&mut self, lease: &str) {
        let read = call_tool(
            &mut self.second,
            "get_mobile_ui",
            json!({"profile_id":"avd","lease_id":lease}),
        )
        .await;
        assert_eq!(
            read.structured_content.unwrap()["xml"],
            "<hierarchy><button text=\"Click\"/></hierarchy>"
        );
        let closed = call_tool(
            &mut self.second,
            "close_mobile_session",
            json!({"profile_id":"avd","lease_id":lease}),
        )
        .await;
        assert_eq!(closed.structured_content.unwrap()["closed"], true);
    }

    async fn create_renewed_lease(&mut self) -> String {
        let renewed = call_tool(
            &mut self.second,
            "create_mobile_session",
            json!({"profile_id":"avd"}),
        )
        .await;
        renewed.structured_content.unwrap()["lease_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn assert_old_lease_is_rejected(&mut self, old_lease: &str) {
        let stale = call_tool(
            &mut self.second,
            "close_mobile_session",
            json!({"profile_id":"avd","lease_id":old_lease}),
        )
        .await;
        assert_eq!(stale.is_error, Some(true));
    }

    async fn close_renewed_lease(&mut self, lease: &str) {
        let closed = call_tool(
            &mut self.second,
            "close_mobile_session",
            json!({"profile_id":"avd","lease_id":lease}),
        )
        .await;
        assert_eq!(closed.is_error, Some(false));
    }

    async fn assert_renewed_lease_is_distinct(&mut self, old_lease: &str) {
        let new_lease = self.create_renewed_lease().await;
        assert_ne!(old_lease, new_lease);
        self.assert_old_lease_is_rejected(old_lease).await;
        self.close_renewed_lease(&new_lease).await;
    }

    fn assert_remote_request_counts(&self) {
        let calls = self.android.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|(method, path, _)| method == "POST" && path == "/session")
                .count(),
            2
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(method, path, _)| method == "DELETE" && path == "/session/fixture-sess-1")
                .count(),
            2
        );
    }

    async fn stop(mut self) {
        appium_test_helpers::close_client(&mut self.second).await;
        self.server.abort();
        assert!(self.server.await.unwrap_err().is_cancelled());
    }
}

async fn run_native_mcp_lease_contract() {
    let mut fixture = McpFixture::start().await;
    fixture.assert_tool_catalog_and_target_rejection().await;
    let lease = fixture.create_first_lease().await;
    fixture.assert_foreign_lease_denied().await;
    fixture.close_first_connection().await;
    fixture.assert_lease_survives_connection_close(&lease).await;
    fixture.assert_renewed_lease_is_distinct(&lease).await;
    fixture.assert_remote_request_counts();
    fixture.stop().await;
}

#[tokio::test]
async fn native_webdriver_android_and_ios_owned_sessions_ui_screenshot_tap_and_cleanup() {
    run_native_webdriver_contract().await;
}

#[tokio::test]
async fn native_http_mcp_reuses_device_lease_across_independent_clients() {
    run_native_mcp_lease_contract().await;
}

// Keep the port bound without listening so parallel fixtures cannot accept the request.
fn refused_endpoint() -> tokio::net::TcpSocket {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    socket
}

fn offline_profile(port: u16) -> Profiles {
    Profiles::parse(
        &json!([{
            "id":"avd","platform":"android",
            "server_url":format!("http://127.0.0.1:{port}"),
            "device_id":"emulator-5554","device_name":"Android fixture",
            "app_id":"org.example.fixture","activity":".Main"
        }])
        .to_string(),
    )
    .unwrap()
}

async fn assert_refused_create_releases_reservation(
    sessions: &Sessions<HttpFactory>,
    path: &std::path::Path,
) {
    assert_eq!(
        sessions.create("first", "avd").await,
        Err(Error::Unavailable)
    );
    let state = std::fs::read_to_string(path).unwrap();
    assert!(state.contains("\"reserved\":[]"));
    assert_eq!(
        sessions.create("second", "avd").await,
        Err(Error::Unavailable)
    );
}

async fn serve_router(router: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (endpoint, server)
}

struct OfflineMcpFixture {
    _refused: tokio::net::TcpSocket,
    client: appium_test_helpers::McpClient,
    server: tokio::task::JoinHandle<()>,
    _state_root: tempfile::TempDir,
    state_path: std::path::PathBuf,
}

fn offline_mcp_router(port: u16, state_path: std::path::PathBuf) -> axum::Router {
    use briareus_appium::mcp::Mobile;
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_service_discovery_rs::ServiceIdentity;
    let sessions =
        Sessions::with_state_file(offline_profile(port), HttpFactory, state_path).unwrap();
    private_mcp_router(
        Mobile::new(sessions),
        ServiceIdentity::new("appium", "Appium", "virtualization").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
}

impl OfflineMcpFixture {
    async fn start() -> Self {
        let refused = refused_endpoint();
        let port = refused.local_addr().unwrap().port();
        let state_root = tempfile::tempdir().unwrap();
        let state_path = state_root.path().join("reservations.json");
        let (endpoint, server) = serve_router(offline_mcp_router(port, state_path.clone())).await;
        let client = appium_test_helpers::connect_client(&endpoint).await;
        Self {
            _refused: refused,
            client,
            server,
            _state_root: state_root,
            state_path,
        }
    }

    async fn assert_create_fails_safely(&mut self) {
        let reply = call_tool(
            &mut self.client,
            "create_mobile_session",
            json!({"profile_id":"avd"}),
        )
        .await;
        assert_eq!(reply.is_error, Some(true));
        let payload = serde_json::to_value(reply).unwrap();
        assert_eq!(
            payload["content"][0]["text"],
            "Configured Appium WebDriver server is unreachable"
        );
        assert!(!payload.to_string().contains("lease_id"));
        assert!(
            std::fs::read_to_string(&self.state_path)
                .unwrap()
                .contains("\"reserved\":[]")
        );
    }

    async fn stop(mut self) {
        appium_test_helpers::close_client(&mut self.client).await;
        self.server.abort();
        assert!(self.server.await.unwrap_err().is_cancelled());
    }
}

fn malformed_session_router(requests: Arc<std::sync::atomic::AtomicUsize>) -> axum::Router {
    use axum::{Json, routing::post};
    use std::sync::atomic::Ordering;
    let seen = requests.clone();
    axum::Router::new().route(
        "/session",
        post(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                Json(json!({"value":{"capabilities":{}}}))
            }
        }),
    )
}

async fn start_malformed_session_server() -> (
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let router = malformed_session_router(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (endpoint, requests, server)
}

async fn assert_malformed_create_fences_profile(
    sessions: &Sessions<HttpFactory>,
    requests: &std::sync::atomic::AtomicUsize,
    path: &std::path::Path,
) {
    assert_eq!(sessions.create("first", "avd").await, Err(Error::Uncertain));
    assert_eq!(
        sessions.create("second", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(std::fs::read_to_string(path).unwrap().contains("\"avd\""));
}

#[tokio::test]
async fn refused_appium_connection_releases_preflight_reservation_without_a_session() {
    let refused = refused_endpoint();
    let profiles = offline_profile(refused.local_addr().unwrap().port());
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("reserved.json");
    let sessions = Sessions::with_state_file(profiles, HttpFactory, path.clone()).unwrap();
    assert_refused_create_releases_reservation(&sessions, &path).await;
}

#[tokio::test]
async fn offline_appium_server_returns_clear_mcp_error_and_releases_reservation() {
    let mut fixture = OfflineMcpFixture::start().await;
    fixture.assert_create_fails_safely().await;
    fixture.stop().await;
}

#[tokio::test]
async fn malformed_successful_new_session_response_is_not_replayed_or_freed() {
    let (url, requests, server) = start_malformed_session_server().await;
    let profiles = Profiles::parse(
        &json!([{
            "id":"avd","platform":"android","server_url":url,
            "device_id":"emulator-5554","device_name":"Android fixture",
            "app_id":"org.example.fixture","activity":".Main"
        }])
        .to_string(),
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("reserved.json");
    let sessions = Sessions::with_state_file(profiles, HttpFactory, path.clone()).unwrap();
    assert_malformed_create_fences_profile(&sessions, &requests, &path).await;
    server.abort();
}
