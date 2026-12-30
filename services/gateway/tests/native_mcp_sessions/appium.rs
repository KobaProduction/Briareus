use super::*;

#[path = "mobile_fixture.rs"]
mod mobile_fixture;
use mobile_fixture::*;

fn appium_initialize_call() -> RpcInvocation<'static> {
    RpcInvocation::new(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-03-26","capabilities":{},
            "clientInfo":{"name":"native-appium-no-panel","version":"1"}
        }),
    )
}

async fn assert_appium_initialize(gateway: &Gateway, token: &str, path: &str) {
    let init = gateway
        .request(path, Some(token), None, appium_initialize_call())
        .await;
    assert_eq!(init.status(), StatusCode::OK);
    let response: Value = init.json().await.unwrap();
    assert_eq!(response["result"]["serverInfo"]["name"], "appium");
}

async fn assert_appium_tool_catalog(gateway: &Gateway, token: &str, path: &str) {
    let list = gateway
        .request(
            path,
            Some(token),
            None,
            RpcInvocation::new(2, "tools/list", json!({})),
        )
        .await;
    assert_eq!(list.status(), StatusCode::OK);
    let response: Value = list.json().await.unwrap();
    let tools = response["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    assert!(tools.iter().any(|tool| tool["name"] == "get_help"));
}

async fn assert_retired_appium_route(gateway: &Gateway, token: &str) {
    let response = gateway
        .request(
            "/mobile/appium/mcp",
            Some(token),
            None,
            RpcInvocation::new(
                12,
                "initialize",
                json!({
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"retired-route","version":"1"}
                }),
            ),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

async fn assert_anonymous_appium_denied(gateway: &Gateway, path: &str) {
    let response = gateway
        .request(
            path,
            None,
            None,
            RpcInvocation::new(3, "tools/list", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn assert_appium_gateway_surface(gateway: &Gateway, token: &str, path: &str) {
    assert_appium_initialize(gateway, token, path).await;
    assert_appium_tool_catalog(gateway, token, path).await;
    assert_retired_appium_route(gateway, token).await;
    assert_anonymous_appium_denied(gateway, path).await;
}

struct AppiumToolCommand {
    id: i64,
    name: &'static str,
    arguments: Value,
}

impl AppiumToolCommand {
    fn new(id: i64, name: &'static str, arguments: Value) -> Self {
        Self {
            id,
            name,
            arguments,
        }
    }
}

async fn appium_tool_call(
    gateway: &Gateway,
    token: &str,
    path: &str,
    command: AppiumToolCommand,
) -> reqwest::Response {
    gateway
        .request(
            path,
            Some(token),
            None,
            RpcInvocation::new(
                command.id,
                "tools/call",
                json!({"name":command.name,"arguments":command.arguments}),
            ),
        )
        .await
}

async fn assert_appium_profiles(gateway: &Gateway, token: &str, path: &str) {
    let profiles = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(4, "list_mobile_profiles", json!({})),
    )
    .await;
    assert_eq!(profiles.status(), StatusCode::OK);
    let response: Value = profiles.json().await.unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["profiles"][0]["profile_id"],
        "avd"
    );
}

async fn create_mobile_lease(gateway: &Gateway, token: &str, path: &str) -> String {
    assert_appium_profiles(gateway, token, path).await;
    let created = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(5, "create_mobile_session", json!({"profile_id":"avd"})),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let response: Value = created.json().await.unwrap();
    assert_eq!(response["result"]["structuredContent"]["created"], true);
    response["result"]["structuredContent"]["lease_id"]
        .as_str()
        .expect("Appium session lease")
        .to_owned()
}

fn owned_mobile(lease: &str) -> Value {
    json!({"profile_id":"avd","lease_id":lease})
}

async fn assert_mobile_xml(gateway: &Gateway, token: &str, path: &str, lease: &str) {
    let xml = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(6, "get_mobile_ui", owned_mobile(lease)),
    )
    .await;
    assert_eq!(xml.status(), StatusCode::OK);
    let response: Value = xml.json().await.unwrap();
    assert!(
        response["result"]["structuredContent"]["xml"]
            .as_str()
            .unwrap()
            .contains("<hierarchy>")
    );
}

async fn assert_mobile_screenshot(gateway: &Gateway, token: &str, path: &str, lease: &str) {
    let image = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(7, "get_mobile_screenshot", owned_mobile(lease)),
    )
    .await;
    assert_eq!(image.status(), StatusCode::OK);
    let response: Value = image.json().await.unwrap();
    assert_eq!(response["result"]["content"][0]["mimeType"], "image/png");
}

fn mobile_find_arguments(lease: &str) -> Value {
    json!({
        "profile_id":"avd","lease_id":lease,
        "strategy":"accessibility id","selector":"open"
    })
}

async fn assert_mobile_find(gateway: &Gateway, token: &str, path: &str, lease: &str) -> String {
    let found = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(8, "find_mobile_element", mobile_find_arguments(lease)),
    )
    .await;
    assert_eq!(found.status(), StatusCode::OK);
    let response: Value = found.json().await.unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["elementId"],
        "button-1"
    );
    "button-1".into()
}

async fn assert_mobile_observation(
    gateway: &Gateway,
    token: &str,
    path: &str,
    lease: &str,
) -> String {
    assert_mobile_xml(gateway, token, path, lease).await;
    assert_mobile_screenshot(gateway, token, path, lease).await;
    assert_mobile_find(gateway, token, path, lease).await
}

async fn assert_mobile_tap(
    gateway: &Gateway,
    token: &str,
    path: &str,
    lease: &str,
    element_id: &str,
) {
    let tapped = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(
            9,
            "tap_mobile_element",
            json!({
                "profile_id":"avd","lease_id":lease,"element_id":element_id
            }),
        ),
    )
    .await;
    assert_eq!(tapped.status(), StatusCode::OK);
}

async fn assert_mobile_back(gateway: &Gateway, token: &str, path: &str, lease: &str) {
    let back = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(10, "mobile_back", owned_mobile(lease)),
    )
    .await;
    assert_eq!(back.status(), StatusCode::OK);
}

async fn assert_mobile_close(gateway: &Gateway, token: &str, path: &str, lease: &str) {
    let closed = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(11, "close_mobile_session", owned_mobile(lease)),
    )
    .await;
    assert_eq!(closed.status(), StatusCode::OK);
    let response: Value = closed.json().await.unwrap();
    assert_eq!(response["result"]["structuredContent"]["closed"], true);
}

async fn assert_mobile_controls(
    gateway: &Gateway,
    token: &str,
    path: &str,
    lease: &str,
    element_id: &str,
) {
    assert_mobile_tap(gateway, token, path, lease, element_id).await;
    assert_mobile_back(gateway, token, path, lease).await;
    assert_mobile_close(gateway, token, path, lease).await;
}

async fn exercise_mobile_session(gateway: &Gateway, token: &str, path: &str) {
    let lease = create_mobile_lease(gateway, token, path).await;
    let element = assert_mobile_observation(gateway, token, path, &lease).await;
    assert_mobile_controls(gateway, token, path, &lease, &element).await;
}

fn gateway_audit_path(gateway: &Gateway) -> PathBuf {
    gateway
        .home
        .join(".local/state/briareus/gateway/audit")
        .join(gateway.origin.rsplit(':').next().unwrap())
        .join("events.ndjson")
}

fn appium_audit_complete(audit: &str) -> bool {
    let records = audit
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let started_ids = records
        .iter()
        .filter(|entry| entry["event"] == "started" && entry["service"] == "appium")
        .filter_map(|entry| entry["id"].as_u64())
        .collect::<HashSet<_>>();
    // Completion omits principal/service; durable ID correlates the admitted call.
    !started_ids.is_empty()
        && ["close_mobile_session", "get_mobile_screenshot"]
            .iter()
            .all(|tool| has_successful_audit_completion(&records, &started_ids, tool))
}

async fn assert_appium_audit(gateway: &Gateway) {
    let record_path = gateway_audit_path(gateway);
    // Gateway completion follows response EOF; wait only for bounded durable visibility.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let audit = fs::read_to_string(&record_path).unwrap();
        if appium_audit_complete(&audit) {
            assert!(!audit.contains("fixture-1") && !audit.contains("button-1"));
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Appium audit was not complete: {audit}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn assert_appium_reservations_empty(path: &PathBuf) {
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .contains("\"reserved\":[]"),
    );
}

async fn ready_appium_hand(
    executable: &str,
    webdriver_origin: &str,
    home: &tempfile::TempDir,
) -> (OwnedChild, String, PathBuf) {
    let reservations = home.path().join("reservations.json");
    let port = unused_port();
    let origin = format!("http://127.0.0.1:{port}");
    let token = "appium-fixture-management-token-0000000000000001";
    let mut child = launch_appium_process(
        executable,
        port,
        &reservations,
        home.path().join("profiles.sqlite"),
        token,
    );
    let client = appium_http_client();
    wait_for_appium(&mut child, &client, &origin).await;
    register_appium_fixture(&client, &origin, webdriver_origin, token).await;
    (child, origin, reservations)
}

async fn exercise_appium_gateway(
    appium_origin: &str,
    remote_calls: &Arc<AtomicUsize>,
    reservations: &PathBuf,
) {
    let issuer = Issuer::start().await;
    let github = Hand::start("GitHub Synthetic").await;
    let signoz = Hand::start("SigNoz Synthetic").await;
    // Both Control Panel origins remain unreachable; Gateway owns OAuth and audit.
    let gateway = Gateway::start_with_appium(&issuer, &github, &signoz, Some(appium_origin)).await;
    let token = issuer.token();
    let path = "/virtualization/appium/mcp";
    assert_appium_gateway_surface(&gateway, &token, path).await;
    exercise_mobile_session(&gateway, &token, path).await;
    assert_eq!(remote_calls.load(Ordering::SeqCst), 10);
    assert_appium_audit(&gateway).await;
    assert_appium_reservations_empty(reservations);
}

#[tokio::test]
#[ignore = "requires BRIAREUS_APPIUM_BIN built from the Appium owner"]
async fn authenticated_gateway_calls_real_appium_without_running_control_panel() {
    let executable = std::env::var("BRIAREUS_APPIUM_BIN")
        .expect("Set BRIAREUS_APPIUM_BIN to the validated native Appium Hand executable");
    let (webdriver_origin, remote_calls, webdriver_task) = start_webdriver_fixture().await;
    let home = tempfile::tempdir().unwrap();
    let (_appium_child, origin, reservations) =
        ready_appium_hand(&executable, &webdriver_origin, &home).await;
    exercise_appium_gateway(&origin, &remote_calls, &reservations).await;
    webdriver_task.abort();
}
