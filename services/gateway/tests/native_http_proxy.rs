//! Real Gateway HTTP proxy wire contract using an entirely local native Rust backend.
//! No production tokens, external identity provider, Python server or Docker.
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use reqwest::{Client, Method, redirect::Policy};
use serde_json::{Value, json};
use std::{
    net::TcpListener as StdListener,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, task::JoinHandle};

#[derive(Clone)]
struct BackendState {
    origin: String,
}

async fn backend(State(state): State<BackendState>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    if path.ends_with("/redirect") {
        let destination = format!("{}/admin/api/welcome", state.origin);
        let callback: String =
            url::form_urlencoded::byte_serialize(destination.as_bytes()).collect();
        let location = format!("{}/admin/api/next?callback={callback}", state.origin);
        return (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
    }
    if path.ends_with("/cookies") {
        let mut answer = (StatusCode::OK, "cookie").into_response();
        answer
            .headers_mut()
            .append(header::SET_COOKIE, "a=1; Path=/".parse().unwrap());
        answer
            .headers_mut()
            .append(header::SET_COOKIE, "b=2; Path=/".parse().unwrap());
        return answer;
    }
    let data = to_bytes(body, 1024 * 1024)
        .await
        .expect("bounded synthetic HTTP body");
    let value = |key| {
        parts
            .headers
            .get(key)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    Json(json!({
        "method": parts.method.as_str(),
        "path": path,
        "query": parts.uri.query().unwrap_or(""),
        "host": value("host"),
        "forwarded_host": value("x-forwarded-host"),
        "forwarded_proto": value("x-forwarded-proto"),
        "cookie": value("cookie"),
        "body": String::from_utf8(data.to_vec()).expect("UTF-8 fixture body"),
    }))
    .into_response()
}

struct Backend {
    origin: String,
    task: JoinHandle<()>,
}
impl Backend {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(backend).with_state(BackendState {
            origin: origin.clone(),
        });
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("synthetic backend");
        });
        Self { origin, task }
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct GatewayProcess(Child);
impl GatewayProcess {
    fn start(port: u16, backend_origin: Option<&str>) -> Self {
        let mut variables = vec![
            ("GATEWAY_TEST_MODE", "true".to_string()),
            ("BIND_HOST", "127.0.0.1".to_string()),
            ("PORT", port.to_string()),
            ("BRIAREUS_NODE_ID", "fixture-node".to_string()),
            ("BUILD_SHA", "fixture-sha".to_string()),
        ];
        if let Some(origin) = backend_origin {
            variables.push(("CONTROL_PANEL_URL", origin.to_string()));
            variables.push(("CONTROL_PANEL_UI_URL", origin.to_string()));
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-gateway"));
        command
            .env_clear()
            .envs(variables)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        Self(command.spawn().expect("built local Gateway binary"))
    }
}
impl Drop for GatewayProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn unused_loopback_port() -> u16 {
    let listener = StdListener::bind("127.0.0.1:0").expect("reserve fixture port");
    listener.local_addr().unwrap().port()
}

async fn wait_for_gateway(client: &Client, url: &str, proc: &mut GatewayProcess) -> Value {
    let start = Instant::now();
    loop {
        if let Ok(reply) = client.get(format!("{url}/health")).send().await
            && reply.status() == StatusCode::OK
        {
            return reply
                .json::<Value>()
                .await
                .expect("native Gateway health JSON");
        }
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "native Gateway did not become healthy"
        );
        assert!(
            proc.0.try_wait().unwrap().is_none(),
            "native Gateway process exited before becoming healthy"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn gateway_serves_mcp_boundary_without_either_panel_origin() {
    let port = unused_loopback_port();
    let gateway = format!("http://127.0.0.1:{port}");
    let mut process = GatewayProcess::start(port, None);
    let client = Client::builder().no_proxy().build().unwrap();
    assert_eq!(
        wait_for_gateway(&client, &gateway, &mut process).await["status"],
        "ok"
    );
    for path in ["/api/health", "/admin/index.html"] {
        let response = client.get(format!("{gateway}{path}")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
    }
    let response = client
        .post(format!("{gateway}/observability/signoz/mcp"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));
}

#[tokio::test]
async fn native_gateway_preserves_http_proxy_wire_and_denies_unauthorized_mcp() {
    let fixture = Backend::start().await;
    let port = unused_loopback_port();
    let gateway = format!("http://127.0.0.1:{port}");
    let mut process = GatewayProcess::start(port, Some(&fixture.origin));
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    assert_eq!(
        wait_for_gateway(&client, &gateway, &mut process).await,
        json!({"status":"ok", "node":"fixture-node", "commit":"fixture-sha"})
    );

    let cases: [(&str, &str, Option<&str>); 6] = [
        ("GET", "/api/users?filter=a%2Fb", None),
        ("POST", "/api/tool", Some("{\"safe\":true}")),
        ("GET", "/admin/index.html", None),
        ("GET", "/api/redirect", None),
        ("GET", "/api/cookies", None),
        ("GET", "/admin/api/realtime", None),
    ];
    for (method, path, body) in cases {
        let mut request = client
            .request(
                Method::from_bytes(method.as_bytes()).unwrap(),
                format!("{gateway}{path}"),
            )
            .header("host", "localhost:18080")
            .header("cookie", "session=test-fixture-cookie")
            .header("x-forwarded-proto", "https");
        if let Some(text) = body {
            request = request.body(text.to_string());
        }
        let response = request.send().await.expect("Gateway HTTP proxy response");
        if path.ends_with("/redirect") {
            assert_eq!(response.status(), StatusCode::FOUND, "case {path}");
            assert_eq!(
                response.headers().get(header::LOCATION).unwrap(),
                "/admin/api/next?callback=%2Fadmin%2Fapi%2Fwelcome",
                "case {path}"
            );
        } else if path.ends_with("/cookies") {
            assert_eq!(response.status(), StatusCode::OK);
            let cookies: Vec<_> = response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .map(|v| v.to_str().unwrap())
                .collect();
            assert_eq!(cookies, ["a=1; Path=/", "b=2; Path=/"]);
        } else if path.starts_with("/admin/api/") {
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "case {path}");
        } else {
            assert_eq!(response.status(), StatusCode::OK, "case {path}");
            let (pathname, query) = path.split_once('?').unwrap_or((path, ""));
            let upstream = if let Some(rest) = pathname.strip_prefix("/api") {
                format!("/admin/api{rest}")
            } else {
                pathname
                    .strip_prefix("/admin")
                    .unwrap_or(pathname)
                    .to_string()
            };
            assert_eq!(
                response.json::<Value>().await.expect("backend proxy body"),
                json!({
                    "method": method,
                    "path": upstream,
                    "query": query,
                    "host":"localhost:18080",
                    "forwarded_host":"localhost:18080",
                    "forwarded_proto":"https",
                    "cookie":"session=test-fixture-cookie",
                    "body": body.unwrap_or("")
                }),
                "case {path}"
            );
        }
    }
    for (path, expected) in [
        ("/mcp", StatusCode::NOT_FOUND),
        ("/observability/signoz/mcp", StatusCode::UNAUTHORIZED),
        ("/unknown", StatusCode::NOT_FOUND),
    ] {
        let response = client
            .post(format!("{gateway}{path}"))
            .header("host", "briareus.example")
            .send()
            .await
            .expect("Gateway identity admission");
        assert_eq!(response.status(), expected, "case {path}");
        if expected == StatusCode::UNAUTHORIZED {
            assert!(
                response
                    .headers()
                    .get(header::WWW_AUTHENTICATE)
                    .is_some_and(|v| v.to_str().unwrap().contains("Bearer")),
                "case {path}: missing Bearer challenge"
            );
        }
    }
}
