//! Public authenticated Gateway-to-Hand MCP session contract on real Rust Gateway.
//! Synthetic loopback OIDC and MCP providers; no Python, production credentials or network.
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::future::join_all;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::Client;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    net::TcpListener as StdListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};

const HOST: &str = "briareus.example";
const AUDIENCE: &str = "fixture-project";
const ROLE: &str = "tambov";
const SESSION: &str = "mcp-session-id";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn unused_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct IssuerState {
    url: String,
    jwks: Value,
}
async fn discovery(State(state): State<Arc<IssuerState>>) -> Json<Value> {
    let url = &state.url;
    Json(json!({
        "issuer":url,"jwks_uri":format!("{url}/keys"),
        "authorization_endpoint":format!("{url}/authorize"),
        "token_endpoint":format!("{url}/token"),
        "response_types_supported":["code"], "subject_types_supported":["public"],
        "id_token_signing_alg_values_supported":["RS256"],
        "token_endpoint_auth_methods_supported":["none"],
        "code_challenge_methods_supported":["S256"]
    }))
}
async fn keys(State(state): State<Arc<IssuerState>>) -> Json<Value> {
    Json(state.jwks.clone())
}
struct Issuer {
    url: String,
    signing: EncodingKey,
    task: JoinHandle<()>,
}
impl Issuer {
    async fn start() -> Self {
        let private = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let signing = EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes());
        let public = private.to_public_key();
        let jwks = json!({"keys":[{
            "kty":"RSA", "kid":"fixture-key-1", "alg":"RS256", "use":"sig",
            "n":URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),
            "e":URL_SAFE_NO_PAD.encode(public.e().to_bytes_be())
        }]});
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(IssuerState {
            url: url.clone(),
            jwks,
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/keys", get(keys))
            .with_state(state);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, signing, task }
    }
    fn token(&self) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("fixture-key-1".to_owned());
        encode(
            &header,
            &json!({
                "iss":self.url,"aud":AUDIENCE,"sub":"fixture-user",
                "client_id":"fixture-client","iat":now()-10,"exp":now()+240,
                "roles":[ROLE]
            }),
            &self.signing,
        )
        .unwrap()
    }
}
impl Drop for Issuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct HandState {
    name: &'static str,
    serial: AtomicUsize,
    active: Mutex<HashSet<String>>,
    tool_calls: AtomicUsize,
}
async fn mcp(State(state): State<Arc<HandState>>, req: Request<Body>) -> Response {
    for private in [header::AUTHORIZATION, header::COOKIE, header::ORIGIN] {
        assert!(
            !req.headers().contains_key(private),
            "public caller header reached Hand"
        );
    }
    assert!(req.headers().contains_key(header::HOST));
    let session = req
        .headers()
        .get(SESSION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if req.method() == Method::DELETE {
        if let Some(session) = session
            && state.active.lock().unwrap().remove(&session)
        {
            return StatusCode::OK.into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    }
    assert_eq!(req.method(), Method::POST);
    let bytes = to_bytes(req.into_body(), 65536).await.unwrap();
    let input: Value = serde_json::from_slice(&bytes).unwrap();
    let method = input["method"].as_str().unwrap_or("");
    if method == "initialize" {
        assert!(session.is_none());
        let id = state.serial.fetch_add(1, Ordering::SeqCst);
        let session = format!("fixture-{}-{id}", state.name.replace(' ', "-"));
        state.active.lock().unwrap().insert(session.clone());
        let body = json!({
            "jsonrpc":"2.0","id":input["id"],
            "result":{"protocolVersion":input["params"]["protocolVersion"],
                "capabilities":{"tools":{},"resources":{},"prompts":{}},
                "serverInfo":{"name":state.name,"version":"1"}}
        });
        return Response::builder()
            .status(200)
            .header("content-type", "application/json")
            .header(SESSION, session)
            .body(Body::from(body.to_string()))
            .unwrap();
    }
    if !session.is_some_and(|s| state.active.lock().unwrap().contains(&s)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method == "notifications/initialized" {
        return StatusCode::ACCEPTED.into_response();
    }
    let result = match method {
        "tools/list" => json!({"tools":[
            {"name":"identify_fixture", "inputSchema":{"type":"object"}},
            {"name":"add_numbers", "inputSchema":{"type":"object"}}]}),
        "tools/call" => match input["params"]["name"].as_str() {
            Some("identify_fixture") => json!({
                "content":[{"type":"text","text":state.name}],
                "structuredContent":{"provider":state.name},"isError":false
            }),
            Some("add_numbers") => {
                state.tool_calls.fetch_add(1, Ordering::SeqCst);
                let left = input["params"]["arguments"]["left"].as_i64().unwrap();
                let right = input["params"]["arguments"]["right"].as_i64().unwrap();
                json!({"content":[{"type":"text","text":(left+right).to_string()}],
                    "structuredContent":{"result":left+right},"isError":false})
            }
            _ => {
                return Json(json!({"jsonrpc":"2.0","id":input["id"],
                "error":{"code":-32602,"message":"Unknown synthetic tool"}}))
                .into_response();
            }
        },
        "resources/list" => {
            json!({"resources":[{"uri":"fixture://marker", "name":"Fixture marker"}]})
        }
        "resources/read" => json!({"contents":[{"uri":"fixture://marker",
            "mimeType":"text/plain","text":format!("Resource from {}",state.name)}]}),
        "prompts/list" => {
            json!({"prompts":[{"name":"fixture_prompt","description":"Synthetic prompt"}]})
        }
        "prompts/get" => json!({"description":format!("Prompt from {}",state.name),
            "messages":[{"role":"user","content":{"type":"text","text":state.name}}]}),
        other => panic!("unsupported synthetic MCP method {other}"),
    };
    Json(json!({"jsonrpc":"2.0","id":input["id"],"result":result})).into_response()
}

struct Hand {
    origin: String,
    state: Arc<HandState>,
    task: JoinHandle<()>,
}
impl Hand {
    async fn start(name: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(HandState {
            name,
            serial: AtomicUsize::new(0),
            active: Mutex::new(HashSet::new()),
            tool_calls: AtomicUsize::new(0),
        });
        let app = Router::new()
            .route("/mcp", any(mcp))
            .with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            origin,
            state,
            task,
        }
    }
}
impl Drop for Hand {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Gateway {
    process: Child,
    home: PathBuf,
    origin: String,
    http: Client,
}
impl Gateway {
    async fn start(issuer: &Issuer, github: &Hand, signoz: &Hand) -> Self {
        Self::start_with_appium(issuer, github, signoz, None).await
    }

    async fn start_with_appium(
        issuer: &Issuer,
        github: &Hand,
        signoz: &Hand,
        appium: Option<&str>,
    ) -> Self {
        let port = unused_port();
        let home = std::env::temp_dir().join(format!(
            "briareus-mcp-sessions-{}-{port}",
            std::process::id()
        ));
        fs::create_dir_all(&home).unwrap();
        let mut targets = json!({"github":github.origin,"signoz":signoz.origin});
        if let Some(origin) = appium {
            targets["appium"] = json!(origin);
        }
        let vars = [
            ("GATEWAY_TEST_MODE", "true".to_owned()),
            ("BIND_HOST", "127.0.0.1".to_owned()),
            ("PORT", port.to_string()),
            ("BRIAREUS_NODE_ID", ROLE.to_owned()),
            ("DEPLOYMENT_ENVIRONMENT", "test".to_owned()),
            ("HOME", home.to_string_lossy().to_string()),
            ("CONTROL_PANEL_URL", "http://127.0.0.1:1".to_owned()),
            ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".to_owned()),
            ("OIDC_ISSUER_URL", issuer.url.clone()),
            ("OIDC_AUDIENCE", AUDIENCE.to_owned()),
            ("SERVICE_URL_GATEWAY", "https://briareus.example".to_owned()),
            ("OIDC_TOKEN_VERIFICATION", "jwt".to_owned()),
            ("OIDC_ROLES_ORGANIZATION_ID", String::new()),
            ("OIDC_JWT_ALGORITHMS", "RS256".to_owned()),
            ("GATEWAY_TEST_TARGETS_JSON", targets.to_string()),
        ];
        let process = Command::new(env!("CARGO_BIN_EXE_briareus-gateway"))
            .env_clear()
            .envs(vars)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("built Gateway binary");
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap();
        let mut gateway = Self {
            process,
            home,
            origin: format!("http://127.0.0.1:{port}"),
            http,
        };
        let start = Instant::now();
        loop {
            assert!(
                gateway.process.try_wait().unwrap().is_none(),
                "Gateway exited before readiness"
            );
            if let Ok(resp) = gateway
                .http
                .get(format!("{}/health", gateway.origin))
                .header(header::HOST, HOST)
                .send()
                .await
                && resp.status() == StatusCode::OK
            {
                return gateway;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "Gateway readiness deadline"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    async fn request(
        &self,
        path: &str,
        bearer: Option<&str>,
        session: Option<&str>,
        id: i64,
        method: &str,
        params: Value,
    ) -> reqwest::Response {
        let mut request = self
            .http
            .post(format!("{}{path}", self.origin))
            .header(header::HOST, HOST)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json")
            .header("mcp-protocol-version", "2025-03-26");
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        if let Some(session) = session {
            request = request.header(SESSION, session);
        }
        request
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[tokio::test]
async fn authenticated_frontend_sessions_relay_real_mcp_tools_resources_prompts_and_isolate_hands()
{
    let issuer = Issuer::start().await;
    let github = Hand::start("GitHub Synthetic").await;
    let signoz = Hand::start("SigNoz Synthetic").await;
    let gateway = Gateway::start(&issuer, &github, &signoz).await;
    let token = issuer.token();
    let routes = [
        ("/svc/github/mcp", "GitHub Synthetic", &github.state),
        (
            "/observability/signoz/mcp",
            "SigNoz Synthetic",
            &signoz.state,
        ),
    ];
    for (path, name, state) in routes {
        let init = gateway
            .request(
                path,
                Some(&token),
                None,
                1,
                "initialize",
                json!({
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"rust-native-session-fixture","version":"1"}
                }),
            )
            .await;
        assert_eq!(init.status(), StatusCode::OK, "{name} initialize");
        let session = init
            .headers()
            .get(SESSION)
            .expect("session set by Hand")
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            init.json::<Value>().await.unwrap()["result"]["serverInfo"]["name"],
            name
        );
        assert_eq!(
            gateway
                .request(
                    path,
                    Some(&token),
                    Some(&session),
                    2,
                    "notifications/initialized",
                    json!({})
                )
                .await
                .status(),
            StatusCode::ACCEPTED
        );

        let list = gateway
            .request(
                path,
                Some(&token),
                Some(&session),
                3,
                "tools/list",
                json!({}),
            )
            .await;
        assert_eq!(list.status(), StatusCode::OK);
        let body = list.json::<Value>().await.unwrap();
        let names = body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(names, ["identify_fixture", "add_numbers"]);
        let identified = gateway
            .request(
                path,
                Some(&token),
                Some(&session),
                4,
                "tools/call",
                json!({"name":"identify_fixture","arguments":{}}),
            )
            .await;
        assert_eq!(identified.status(), StatusCode::OK);
        assert_eq!(
            identified.json::<Value>().await.unwrap()["result"]["structuredContent"]["provider"],
            name
        );

        for (number, method, params, key, expected) in [
            (
                5,
                "resources/list",
                json!({}),
                "resources",
                "fixture://marker",
            ),
            (6, "prompts/list", json!({}), "prompts", "fixture_prompt"),
        ] {
            let response = gateway
                .request(path, Some(&token), Some(&session), number, method, params)
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = response.json::<Value>().await.unwrap();
            assert!(
                body["result"][key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["uri"].as_str() == Some(expected)
                        || entry["name"].as_str() == Some(expected))
            );
        }
        for (number, method, params) in [
            (7, "resources/read", json!({"uri":"fixture://marker"})),
            (
                8,
                "prompts/get",
                json!({"name":"fixture_prompt","arguments":{}}),
            ),
        ] {
            let response = gateway
                .request(path, Some(&token), Some(&session), number, method, params)
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(
                response.json::<Value>().await.unwrap()["result"]
                    .to_string()
                    .contains(name)
            );
        }
        let calls = (0..12).map(|id| {
            gateway.request(
                path,
                Some(&token),
                Some(&session),
                100 + id,
                "tools/call",
                json!({"name":"add_numbers","arguments":{"left":id,"right":3}}),
            )
        });
        for (id, response) in join_all(calls).await.into_iter().enumerate() {
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "parallel request {id} on {name}"
            );
            let body = response.json::<Value>().await.unwrap();
            assert_eq!(body["result"]["structuredContent"]["result"], id + 3);
        }
        assert_eq!(state.tool_calls.load(Ordering::SeqCst), 12);
        let invalid = gateway
            .request(
                path,
                Some(&token),
                Some(&session),
                250,
                "tools/call",
                json!({"name":"does_not_exist","arguments":{}}),
            )
            .await;
        assert_eq!(invalid.status(), StatusCode::OK);
        assert!(
            invalid
                .json::<Value>()
                .await
                .unwrap()
                .get("error")
                .is_some()
        );
        assert_eq!(
            gateway
                .request(
                    path,
                    Some("invalid"),
                    Some(&session),
                    251,
                    "tools/list",
                    json!({})
                )
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            gateway
                .request(path, None, Some(&session), 252, "tools/list", json!({}))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        gateway
            .request("/mcp", Some(&token), None, 900, "initialize", json!({}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

fn has_successful_audit_completion(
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

async fn register_appium_fixture(client: &Client, origin: &str, webdriver: &str, token: &str) {
    let profile = json!({
        "id":"avd","platform":"android","server_url":webdriver,
        "device_id":"emulator-5554","device_name":"Android fixture",
        "app_id":"org.example.fixture","activity":".Main"
    });
    let checked = client
        .post(format!("{origin}/internal/appium/profiles/verify"))
        .bearer_auth(token)
        .json(&json!({"revision":1,"profile":profile}))
        .send()
        .await
        .unwrap();
    assert_eq!(checked.status(), StatusCode::OK);
    let response: Value = checked.json().await.unwrap();
    let proof = response["proof"].as_str().expect("verified W3C proof");
    let saved = client
        .put(format!("{origin}/internal/appium/profiles"))
        .bearer_auth(token)
        .json(&json!({"revision":1,"profiles":[profile],
            "verifications":[{"id":"avd","proof":proof}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(saved.json::<Value>().await.unwrap()["revision"], 2);
}

#[tokio::test]
#[ignore = "requires BRIAREUS_APPIUM_BIN built from the Appium owner"]
async fn authenticated_gateway_calls_real_appium_without_running_control_panel() {
    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let executable = std::env::var("BRIAREUS_APPIUM_BIN")
        .expect("Set BRIAREUS_APPIUM_BIN to the validated native Appium Hand executable");
    let webdriver_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let webdriver_origin = format!("http://{}", webdriver_listener.local_addr().unwrap());
    let remote_calls = Arc::new(AtomicUsize::new(0));
    let calls = remote_calls.clone();
    let webdriver = Router::new().fallback(any(move |request: Request<Body>| {
        let calls = calls.clone();
        async move {
            let method = request.method().clone();
            let path = request.uri().path().to_owned();
            let payload = to_bytes(request.into_body(), 8192).await.unwrap();
            let body: Value = if payload.is_empty() {
                json!({})
            } else {
                serde_json::from_slice(&payload).unwrap()
            };
            let value = match (method, path.as_str()) {
                (Method::POST, "/session") => {
                    let caps = &body["capabilities"]["alwaysMatch"];
                    assert_eq!(caps["platformName"], "Android");
                    assert_eq!(caps["appium:automationName"], "UiAutomator2");
                    assert_eq!(caps["appium:udid"], "emulator-5554");
                    assert!(caps.get("appium:app").is_none());
                    json!({"sessionId":"fixture-1","capabilities":caps})
                }
                (Method::GET, "/session/fixture-1/source") => {
                    json!("<hierarchy><button text=\"Open\"/></hierarchy>")
                }
                (Method::GET, "/session/fixture-1/screenshot") => {
                    json!("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL+nAAAAABJRU5ErkJggg==")
                }
                (Method::POST, "/session/fixture-1/element") => {
                    assert_eq!(body["using"], "accessibility id");
                    assert_eq!(body["value"], "open");
                    json!({"element-6066-11e4-a52e-4f735466cecf":"button-1"})
                }
                (Method::POST, "/session/fixture-1/element/button-1/click") |
                (Method::POST, "/session/fixture-1/back") |
                (Method::DELETE, "/session/fixture-1") => Value::Null,
                (method, path) => panic!("unexpected fixture WebDriver operation: {method} {path}"),
            };
            calls.fetch_add(1, Ordering::SeqCst);
            Json(json!({"value":value}))
        }
    }));
    let webdriver_task =
        tokio::spawn(async move { axum::serve(webdriver_listener, webdriver).await.unwrap() });

    let home = tempfile::tempdir().unwrap();
    let reservations = home.path().join("reservations.json");
    let appium_port = unused_port();
    let appium_origin = format!("http://127.0.0.1:{appium_port}");
    let admin_token = "appium-fixture-management-token-0000000000000001";
    let mut child = OwnedChild(
        Command::new(executable)
            .env_clear()
            .env("PORT", appium_port.to_string())
            .env("BIND_HOST", "127.0.0.1")
            .env("DEPLOYMENT_ENVIRONMENT", "test")
            .env("RUST_MCP_DISCOVERY_ENABLED", "false")
            .env("APPIUM_STATE_PATH", &reservations)
            .env("APPIUM_DATABASE_BACKEND", "sqlite")
            .env("APPIUM_SQLITE_PATH", home.path().join("profiles.sqlite"))
            .env("BRIAREUS_SERVICE_TOKEN", admin_token)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("launch real Appium process with no Control Panel configuration"),
    );
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "Appium exited before readiness"
        );
        if let Ok(response) = client.get(format!("{appium_origin}/health")).send().await
            && response.status() == StatusCode::OK
        {
            break;
        }
        assert!(Instant::now() < until, "Appium readiness deadline");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    register_appium_fixture(&client, &appium_origin, &webdriver_origin, admin_token).await;

    let issuer = Issuer::start().await;
    let github = Hand::start("GitHub Synthetic").await;
    let signoz = Hand::start("SigNoz Synthetic").await;
    // The test Gateway has only unreachable Control Panel origins, no panel
    // process or API. OAuth verification and its audit are owned by Gateway.
    let gateway = Gateway::start_with_appium(&issuer, &github, &signoz, Some(&appium_origin)).await;
    let token = issuer.token();
    let path = "/virtualization/appium/mcp";
    let init = gateway
        .request(
            path,
            Some(&token),
            None,
            1,
            "initialize",
            json!({
                "protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"native-appium-no-panel","version":"1"}
            }),
        )
        .await;
    assert_eq!(init.status(), StatusCode::OK);
    assert_eq!(
        init.json::<Value>().await.unwrap()["result"]["serverInfo"]["name"],
        "appium"
    );
    let list = gateway
        .request(path, Some(&token), None, 2, "tools/list", json!({}))
        .await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(
        list.json::<Value>().await.unwrap()["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    // The operator selected a new namespace, not an alias. A valid bearer
    // must not make the retired route resolve to this Hand.
    assert_eq!(
        gateway
            .request(
                "/mobile/appium/mcp",
                Some(&token),
                None,
                12,
                "initialize",
                json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"retired-route","version":"1"}})
            )
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        gateway
            .request(path, None, None, 3, "tools/list", json!({}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let call = |id, name: &'static str, args: Value| {
        gateway.request(
            path,
            Some(&token),
            None,
            id,
            "tools/call",
            json!({"name":name,"arguments":args}),
        )
    };
    let profiles = call(4, "list_mobile_profiles", json!({})).await;
    assert_eq!(profiles.status(), StatusCode::OK);
    assert_eq!(
        profiles.json::<Value>().await.unwrap()["result"]["structuredContent"]["profiles"][0]["profile_id"],
        "avd"
    );
    let created = call(5, "create_mobile_session", json!({"profile_id":"avd"})).await;
    assert_eq!(created.status(), StatusCode::OK);
    let response: Value = created.json().await.unwrap();
    assert_eq!(response["result"]["structuredContent"]["created"], true);
    let lease = response["result"]["structuredContent"]["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let owned = json!({"profile_id":"avd","lease_id":lease});
    let xml = call(6, "get_mobile_ui", owned.clone()).await;
    assert_eq!(xml.status(), StatusCode::OK);
    assert!(
        xml.json::<Value>().await.unwrap()["result"]["structuredContent"]["xml"]
            .as_str()
            .unwrap()
            .contains("<hierarchy>")
    );
    let image = call(7, "get_mobile_screenshot", owned.clone()).await;
    assert_eq!(image.status(), StatusCode::OK);
    assert_eq!(
        image.json::<Value>().await.unwrap()["result"]["content"][0]["mimeType"],
        "image/png"
    );
    let found = call(
        8,
        "find_mobile_element",
        json!({
            "profile_id":"avd","lease_id":lease,"strategy":"accessibility id","selector":"open"
        }),
    )
    .await;
    assert_eq!(found.status(), StatusCode::OK);
    assert_eq!(
        found.json::<Value>().await.unwrap()["result"]["structuredContent"]["elementId"],
        "button-1"
    );
    assert_eq!(
        call(
            9,
            "tap_mobile_element",
            json!({
                "profile_id":"avd","lease_id":lease,"element_id":"button-1"
            })
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        call(10, "mobile_back", owned.clone()).await.status(),
        StatusCode::OK
    );
    let closed = call(11, "close_mobile_session", owned).await;
    assert_eq!(closed.status(), StatusCode::OK);
    assert_eq!(
        closed.json::<Value>().await.unwrap()["result"]["structuredContent"]["closed"],
        true
    );
    assert_eq!(remote_calls.load(Ordering::SeqCst), 10);
    let record_path = gateway
        .home
        .join(".local/state/briareus/gateway/audit")
        .join(gateway.origin.rsplit(':').next().unwrap())
        .join("events.ndjson");
    // Gateway records completion asynchronously at response EOF; check for
    // durable journal visibility with a bounded deadline, not immediately.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let audit = fs::read_to_string(&record_path).unwrap();
        let records = audit
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let started_ids = records
            .iter()
            .filter(|entry| entry["event"] == "started" && entry["service"] == "appium")
            .filter_map(|entry| entry["id"].as_u64())
            .collect::<HashSet<_>>();
        // Completion intentionally omits subject/service; the durable ID
        // correlates its sanitized outcome with the authenticated admission.
        let both_succeeded = ["close_mobile_session", "get_mobile_screenshot"]
            .iter()
            .all(|tool| has_successful_audit_completion(&records, &started_ids, tool));
        if !started_ids.is_empty() && both_succeeded {
            assert!(!audit.contains("fixture-1") && !audit.contains("button-1"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Appium audit was not complete: {audit}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        fs::read_to_string(reservations)
            .unwrap()
            .contains("\"reserved\":[]")
    );
    webdriver_task.abort();
}
