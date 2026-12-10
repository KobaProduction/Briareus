//! Isolated HTTP W3C/Appium endpoint fixture; no real phone, AVD or Xcode.
use appium_test_helpers::Fixture;
use briareus_appium::{
    Error,
    engine::HttpFactory,
    profiles::{Operation, Profiles},
    sessions::Sessions,
};
use serde_json::json;

mod appium_test_helpers {
    use axum::{
        Json, Router,
        body::{Body, to_bytes},
        extract::State,
        http::{Method, Request, StatusCode},
        routing::any,
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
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
    async fn handle(
        State(state): State<Arc<FixtureState>>,
        request: Request<Body>,
    ) -> (StatusCode, Json<Value>) {
        let method = request.method().clone();
        let path = request.uri().path().to_owned();
        let input = to_bytes(request.into_body(), 8192).await.unwrap();
        let value: Value = if input.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&input).unwrap()
        };
        state
            .calls
            .lock()
            .unwrap()
            .push((method.to_string(), path.clone(), value.clone()));
        let path = path.trim_start_matches("/wd/hub");
        let body = match (method.clone(), path) {
            (Method::POST, "/session") => {
                let caps = &value["capabilities"]["alwaysMatch"];
                assert_eq!(value["capabilities"]["firstMatch"], json!([{}]));
                assert_eq!(caps["appium:noReset"], true);
                assert_eq!(caps["appium:fullReset"], false);
                assert!(caps["appium:app"].is_null());
                assert!(
                    caps["appium:automationName"] == "UiAutomator2"
                        || caps["appium:automationName"] == "XCUITest"
                );
                assert!(caps["platformName"] == "Android" || caps["platformName"] == "iOS");
                if caps["platformName"] == "Android" {
                    assert_eq!(caps["appium:uiautomator2ServerLaunchTimeout"], 120_000);
                } else {
                    assert!(caps.get("appium:uiautomator2ServerLaunchTimeout").is_none());
                }
                json!({"value":{"sessionId":"fixture-sess-1","capabilities":caps}})
            }
            (Method::GET, "/session/fixture-sess-1/source") => {
                json!({"value":"<hierarchy><button text=\"Click\"/></hierarchy>"})
            }
            (Method::GET, "/session/fixture-sess-1/screenshot") => {
                // A tiny valid PNG. The MCP Hand must publish an image block.
                let data=STANDARD.encode(base64::engine::general_purpose::STANDARD.decode(
                    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL+nAAAAABJRU5ErkJggg=="
                ).unwrap());
                json!({"value":data})
            }
            (Method::POST, "/session/fixture-sess-1/element") => {
                assert_eq!(value["using"], "accessibility id");
                assert_eq!(value["value"], "btn");
                json!({"value":{"element-6066-11e4-a52e-4f735466cecf":"fixture-button-1"}})
            }
            (Method::POST, "/session/fixture-sess-1/element/fixture-button-1/click") => {
                json!({"value":null})
            }
            (Method::POST, "/session/fixture-sess-1/back") => json!({"value":null}),
            (Method::DELETE, "/session/fixture-sess-1") => json!({"value":null}),
            _ => panic!("unexpected native W3C request: {} {path}", method),
        };
        (StatusCode::OK, Json(body))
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

#[tokio::test]
async fn native_webdriver_android_and_ios_owned_sessions_ui_screenshot_tap_and_cleanup() {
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
    for (id, owner) in [("avd", "lease-a"), ("sim", "lease-b")] {
        let xml = sessions
            .operate(owner, id, &Operation::Hierarchy {})
            .await
            .unwrap();
        assert_eq!(
            xml.structured_content.unwrap()["xml"],
            "<hierarchy><button text=\"Click\"/></hierarchy>"
        );
        let img = sessions
            .operate(owner, id, &Operation::Screenshot {})
            .await
            .unwrap();
        let rendered = serde_json::to_value(img).unwrap();
        assert_eq!(rendered["content"][0]["type"], "image");
        assert_eq!(rendered["content"][0]["mimeType"], "image/png");
        let element = sessions
            .operate(
                owner,
                id,
                &Operation::Find {
                    strategy: "accessibility id".into(),
                    selector: "btn".into(),
                },
            )
            .await
            .unwrap();
        let element_id = element.structured_content.unwrap()["elementId"]
            .as_str()
            .unwrap()
            .to_owned();
        let tap = sessions
            .operate(owner, id, &Operation::Tap { element_id })
            .await
            .unwrap();
        assert_eq!(tap.structured_content.unwrap()["tapped"], true);
        assert!(
            sessions
                .operate(owner, id, &Operation::Back {})
                .await
                .unwrap()
                .structured_content
                .is_some()
        );
        sessions.close(owner, id).await.unwrap();
    }
    assert_eq!(android.calls().len(), 7);
    assert_eq!(ios.calls().len(), 7);
    assert_eq!(android.calls()[0].0, "POST");
    assert_eq!(android.calls()[0].1, "/session");
    assert_eq!(ios.calls()[0].1, "/wd/hub/session");
    assert_eq!(
        ios.calls().last().unwrap().1,
        "/wd/hub/session/fixture-sess-1"
    );
    assert_eq!(android.calls().last().unwrap().0, "DELETE");
    // Confirm remote deletion freed the device for a new owner.
    sessions.create("lease-b", "avd").await.unwrap();
    sessions.close("lease-b", "avd").await.unwrap();
}

#[tokio::test]
async fn native_http_mcp_reuses_device_lease_across_independent_clients() {
    use briareus_appium::mcp::Mobile;
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_service_discovery_rs::ServiceIdentity;
    use rmcp::{
        ServiceExt,
        model::CallToolRequestParams,
        transport::{
            StreamableHttpClientTransport,
            streamable_http_client::StreamableHttpClientTransportConfig,
        },
    };
    use std::time::Duration;

    let android = Fixture::new().await;
    let ios = Fixture::new().await;
    let handler = Mobile::new(Sessions::new(profiles(&android, &ios), HttpFactory));
    let app = private_mcp_router(
        handler,
        ServiceIdentity::new("appium", "Appium", "virtualization").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let connect = || {
        StreamableHttpClientTransport::with_client(
            reqwest::Client::new(),
            StreamableHttpClientTransportConfig::with_uri(url.clone())
                .reinit_on_expired_session(false),
        )
    };
    let mut first = ().serve(connect()).await.unwrap();
    let mut second = ().serve(connect()).await.unwrap();
    assert_eq!(first.peer().list_all_tools().await.unwrap().len(), 8);
    let call = |name: &'static str, args: serde_json::Value| {
        CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone())
    };
    let rejected = first
        .peer()
        .call_tool(call(
            "create_mobile_session",
            json!({"profile_id":"avd","remoteServerUrl":"http://unauthorized.invalid:4723"}),
        ))
        .await
        .unwrap();
    assert_eq!(rejected.is_error, Some(true));

    let created = first
        .peer()
        .call_tool(call("create_mobile_session", json!({"profile_id":"avd"})))
        .await
        .unwrap();
    let data = created.structured_content.unwrap();
    assert_eq!(data["created"], true);
    let lease = data["lease_id"].as_str().unwrap().to_owned();

    let denied = second
        .peer()
        .call_tool(call(
            "get_mobile_ui",
            json!({"profile_id":"avd","lease_id":uuid::Uuid::new_v4().to_string()}),
        ))
        .await
        .unwrap();
    assert_eq!(denied.is_error, Some(true));

    // Closing one downstream MCP connection does not delete the upstream
    // Appium device session or reset the separately issued session lease.
    let _ = first.close_with_timeout(Duration::from_secs(2)).await;
    let read = second
        .peer()
        .call_tool(call(
            "get_mobile_ui",
            json!({"profile_id":"avd","lease_id":lease}),
        ))
        .await
        .unwrap();
    assert_eq!(
        read.structured_content.unwrap()["xml"],
        "<hierarchy><button text=\"Click\"/></hierarchy>"
    );
    assert_eq!(
        second
            .peer()
            .call_tool(call(
                "close_mobile_session",
                json!({"profile_id":"avd","lease_id":lease})
            ))
            .await
            .unwrap()
            .structured_content
            .unwrap()["closed"],
        true
    );

    let renewed = second
        .peer()
        .call_tool(call("create_mobile_session", json!({"profile_id":"avd"})))
        .await
        .unwrap();
    let new_lease = renewed.structured_content.unwrap()["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(lease, new_lease);
    assert_eq!(
        second
            .peer()
            .call_tool(call(
                "close_mobile_session",
                json!({"profile_id":"avd","lease_id":lease})
            ))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    second
        .peer()
        .call_tool(call(
            "close_mobile_session",
            json!({"profile_id":"avd","lease_id":new_lease}),
        ))
        .await
        .unwrap();
    let _ = second.close_with_timeout(Duration::from_secs(2)).await;
    server.abort();
    assert_eq!(
        android
            .calls()
            .iter()
            .filter(|(method, path, _)| method == "POST" && path == "/session")
            .count(),
        2
    );
    assert_eq!(
        android
            .calls()
            .iter()
            .filter(|(method, path, _)| method == "DELETE" && path == "/session/fixture-sess-1")
            .count(),
        2
    );
}

#[tokio::test]
async fn refused_appium_connection_releases_preflight_reservation_without_a_session() {
    let disposable = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = disposable.local_addr().unwrap().port();
    drop(disposable);
    let profiles = Profiles::parse(
        &json!([{
            "id":"avd","platform":"android",
            "server_url":format!("http://127.0.0.1:{port}"),
            "device_id":"emulator-5554","device_name":"Android fixture",
            "app_id":"org.example.fixture","activity":".Main"
        }])
        .to_string(),
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let file = state.path().join("reserved.json");
    let sessions = Sessions::with_state_file(profiles, HttpFactory, file.clone()).unwrap();
    assert_eq!(
        sessions.create("first", "avd").await,
        Err(Error::Unavailable)
    );
    let bytes = std::fs::read_to_string(&file).unwrap();
    assert!(bytes.contains("\"reserved\":[]"));
    // A confirmed connect failure cannot have created a remote session,
    // so the preflight fence is released; retry is not permanently blocked.
    assert_eq!(
        sessions.create("second", "avd").await,
        Err(Error::Unavailable)
    );
}

#[tokio::test]
async fn offline_appium_server_returns_clear_mcp_error_and_releases_reservation() {
    use briareus_appium::mcp::Mobile;
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_service_discovery_rs::ServiceIdentity;
    use rmcp::{
        ServiceExt,
        model::CallToolRequestParams,
        transport::{
            StreamableHttpClientTransport,
            streamable_http_client::StreamableHttpClientTransportConfig,
        },
    };

    let ephemeral = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = ephemeral.local_addr().unwrap().port();
    drop(ephemeral);
    let profiles = Profiles::parse(
        &json!([{
            "id": "avd", "platform": "android",
            "server_url": format!("http://127.0.0.1:{port}"),
            "device_id": "emulator-5554", "device_name": "Android fixture",
            "app_id": "org.example.fixture", "activity": ".Main"
        }])
        .to_string(),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("reservations.json");
    let sessions = Sessions::with_state_file(profiles, HttpFactory, state.clone()).unwrap();
    let router = private_mcp_router(
        Mobile::new(sessions),
        ServiceIdentity::new("appium", "Appium", "virtualization").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let transport = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(endpoint),
    );
    let client = ().serve(transport).await.unwrap();
    let reply = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("create_mobile_session")
                .with_arguments(json!({"profile_id":"avd"}).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(reply.is_error, Some(true));
    let payload = serde_json::to_value(&reply).unwrap();
    assert_eq!(
        payload["content"][0]["text"],
        "Configured Appium WebDriver server is unreachable"
    );
    assert!(!payload.to_string().contains("lease_id"));
    assert!(
        std::fs::read_to_string(&state)
            .unwrap()
            .contains("\"reserved\":[]")
    );
    server.abort();
}

#[tokio::test]
async fn malformed_successful_new_session_response_is_not_replayed_or_freed() {
    use axum::{Json, Router, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let router = Router::new().route(
        "/session",
        post(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                Json(json!({"value":{"capabilities":{}}}))
            }
        }),
    );
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", server.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(server, router).await.unwrap() });
    let profiles = Profiles::parse(
        &json!([{
            "id":"avd","platform":"android","server_url":host,
            "device_id":"emulator-5554","device_name":"Android fixture",
            "app_id":"org.example.fixture","activity":".Main"
        }])
        .to_string(),
    )
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("reserved.json");
    let sessions = Sessions::with_state_file(profiles, HttpFactory, file.clone()).unwrap();
    assert_eq!(sessions.create("first", "avd").await, Err(Error::Uncertain));
    assert_eq!(
        sessions.create("second", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(std::fs::read_to_string(&file).unwrap().contains("\"avd\""));
    task.abort();
}
