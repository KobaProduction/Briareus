use super::*;

pub(super) fn has_successful_audit_completion(
    records: &[Value],
    started_ids: &HashSet<u64>,
    tool: &str,
) -> bool {
    records.iter().any(|record| {
        record["event"] == "completed"
            && record["tool"] == tool
            && record["mcp_outcome"] == "succeeded"
            && record["id"]
                .as_u64()
                .is_some_and(|id| started_ids.contains(&id))
    })
}

fn synthetic_appium_profile(webdriver: &str) -> Value {
    json!({
        "id":"avd","platform":"android","server_url":webdriver,
        "device_id":"emulator-5554","device_name":"Android fixture",
        "app_id":"org.example.fixture","activity":".Main"
    })
}

async fn verify_appium_profile(
    client: &Client,
    origin: &str,
    token: &str,
    profile: &Value,
) -> String {
    let checked = client
        .post(format!("{origin}/internal/appium/profiles/verify"))
        .bearer_auth(token)
        .json(&json!({"revision":1,"profile":profile}))
        .send()
        .await
        .unwrap();
    assert_eq!(checked.status(), StatusCode::OK);
    let response: Value = checked.json().await.unwrap();
    response["proof"]
        .as_str()
        .expect("verified W3C proof")
        .to_owned()
}

pub(super) async fn register_appium_fixture(
    client: &Client,
    origin: &str,
    webdriver: &str,
    token: &str,
) {
    let profile = synthetic_appium_profile(webdriver);
    let proof = verify_appium_profile(client, origin, token, &profile).await;
    let saved = client
        .put(format!("{origin}/internal/appium/profiles"))
        .bearer_auth(token)
        .json(&json!({
            "revision":1,"profiles":[profile],
            "verifications":[{"id":"avd","proof":proof}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(saved.json::<Value>().await.unwrap()["revision"], 2);
}

pub(super) struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn synthetic_webdriver_session(body: &Value) -> Value {
    let capabilities = &body["capabilities"]["alwaysMatch"];
    assert_eq!(capabilities["platformName"], "Android");
    assert_eq!(capabilities["appium:automationName"], "UiAutomator2");
    assert_eq!(capabilities["appium:udid"], "emulator-5554");
    assert!(capabilities.get("appium:app").is_none());
    json!({"sessionId":"fixture-1","capabilities":capabilities})
}

fn synthetic_webdriver_element(body: &Value) -> Value {
    assert_eq!(body["using"], "accessibility id");
    assert_eq!(body["value"], "open");
    json!({"element-6066-11e4-a52e-4f735466cecf":"button-1"})
}

fn synthetic_webdriver_result(method: Method, path: &str, body: &Value) -> Value {
    match (method, path) {
        (Method::POST, "/session") => synthetic_webdriver_session(body),
        (Method::GET, "/session/fixture-1/source") => {
            json!("<hierarchy><button text=\"Open\"/></hierarchy>")
        }
        (Method::GET, "/session/fixture-1/screenshot") => json!(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL+nAAAAABJRU5ErkJggg=="
        ),
        (Method::POST, "/session/fixture-1/element") => synthetic_webdriver_element(body),
        (Method::POST, "/session/fixture-1/element/button-1/click")
        | (Method::POST, "/session/fixture-1/back")
        | (Method::DELETE, "/session/fixture-1") => Value::Null,
        (method, path) => panic!("unexpected fixture WebDriver operation: {method} {path}"),
    }
}

async fn webdriver_request(
    State(calls): State<Arc<AtomicUsize>>,
    request: Request<Body>,
) -> Json<Value> {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let payload = to_bytes(request.into_body(), 8192).await.unwrap();
    let body: Value = if payload.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&payload).unwrap()
    };
    let value = synthetic_webdriver_result(method, &path, &body);
    calls.fetch_add(1, Ordering::SeqCst);
    Json(json!({"value":value}))
}

pub(super) async fn start_webdriver_fixture() -> (String, Arc<AtomicUsize>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .fallback(any(webdriver_request))
        .with_state(calls.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (origin, calls, task)
}

pub(super) fn appium_http_client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}

pub(super) fn launch_appium_process(
    executable: &str,
    port: u16,
    reservations: &PathBuf,
    database: PathBuf,
    admin_token: &str,
) -> OwnedChild {
    OwnedChild(
        Command::new(executable)
            .env_clear()
            .env("PORT", port.to_string())
            .env("BIND_HOST", "127.0.0.1")
            .env("DEPLOYMENT_ENVIRONMENT", "test")
            .env("RUST_MCP_DISCOVERY_ENABLED", "false")
            .env("APPIUM_STATE_PATH", reservations)
            .env("APPIUM_DATABASE_BACKEND", "sqlite")
            .env("APPIUM_SQLITE_PATH", database)
            .env("BRIAREUS_SERVICE_TOKEN", admin_token)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("launch real Appium process with no Control Panel configuration"),
    )
}

pub(super) async fn wait_for_appium(child: &mut OwnedChild, client: &Client, origin: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "Appium exited before readiness"
        );
        if let Ok(response) = client.get(format!("{origin}/health")).send().await
            && response.status() == StatusCode::OK
        {
            return;
        }
        assert!(Instant::now() < deadline, "Appium readiness deadline");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}
