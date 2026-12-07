//! Live Gateway WebSocket relay contract with synthetic OIDC and private panel.
//! No production tokens, networks, Python fixtures or browser credentials.
use axum::{
    Json, Router,
    extract::{
        State,
        ws::{Message as AxumMessage, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpListener as StdListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        self,
        client::IntoClientRequest,
        http::{HeaderValue, header as ws_header},
        protocol::Message,
    },
};

const PUBLIC_ORIGIN: &str = "https://briareus.example";
const PUBLIC_HOST: &str = "briareus.example";
const AUDIENCE: &str = "fixture-project";
const NODE_ROLE: &str = "tambov";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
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
    fn token(&self, expires_at: u64) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("fixture-key-1".to_owned());
        encode(
            &header,
            &json!({
                "iss":self.url,"aud":AUDIENCE,"sub":"fixture-user",
                "client_id":"fixture-client","iat":now()-10,"exp":expires_at,
                "roles":[NODE_ROLE]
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

async fn panel_route(
    headers: HeaderMap,
    path: axum::http::Uri,
    upgrade: WebSocketUpgrade,
) -> Response {
    // Reject sensitive client headers or unexpected private identity/route forwarding.
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .is_none_or(|h| !h.starts_with("Bearer "))
        || headers.get(header::ORIGIN).and_then(|h| h.to_str().ok()) != Some(PUBLIC_ORIGIN)
        || headers.contains_key(header::COOKIE)
        || headers
            .get(header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|h| h.to_str().ok())
            != Some("briareus.v1")
        || headers
            .get("x-forwarded-proto")
            .and_then(|h| h.to_str().ok())
            != Some("https")
        || headers
            .get("x-forwarded-host")
            .and_then(|h| h.to_str().ok())
            != Some(PUBLIC_HOST)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let path = path.path().to_owned();
    upgrade
        .protocols(["briareus.v1"])
        .on_upgrade(move |mut ws: WebSocket| async move {
            if ws
                .send(AxumMessage::Text(format!("private-upstream:{path}").into()))
                .await
                .is_err()
            {
                return;
            }
            while let Some(Ok(message)) = ws.next().await {
                if matches!(message, AxumMessage::Close(_)) {
                    break;
                }
                if matches!(message, AxumMessage::Text(_) | AxumMessage::Binary(_))
                    && ws.send(message).await.is_err()
                {
                    break;
                }
            }
        })
}

struct Panel {
    origin: String,
    task: JoinHandle<()>,
}
impl Panel {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/admin/api/realtime", get(panel_route))
            .route("/admin/api/browser/operator/ws", get(panel_route))
            .route("/admin/api/browser/cdp/page/{target_id}", get(panel_route));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { origin, task }
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn unused_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Gateway {
    process: Child,
    home: PathBuf,
    port: u16,
}
impl Gateway {
    async fn start(issuer: &Issuer, panel: &Panel) -> Self {
        let port = unused_port();
        let home =
            std::env::temp_dir().join(format!("briareus-websocket-{}-{port}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let vars = [
            ("GATEWAY_TEST_MODE", "true".to_owned()),
            ("BIND_HOST", "127.0.0.1".to_owned()),
            ("PORT", port.to_string()),
            ("BRIAREUS_NODE_ID", NODE_ROLE.to_owned()),
            ("DEPLOYMENT_ENVIRONMENT", "test".to_owned()),
            ("HOME", home.to_string_lossy().to_string()),
            ("CONTROL_PANEL_URL", panel.origin.clone()),
            ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".to_owned()),
            ("OIDC_ISSUER_URL", issuer.url.clone()),
            ("OIDC_AUDIENCE", AUDIENCE.to_owned()),
            ("SERVICE_URL_GATEWAY", PUBLIC_ORIGIN.to_owned()),
            ("OIDC_TOKEN_VERIFICATION", "jwt".to_owned()),
            ("OIDC_ROLES_ORGANIZATION_ID", String::new()),
            ("OIDC_JWT_ALGORITHMS", "RS256".to_owned()),
            ("GATEWAY_TEST_TARGETS_JSON", "{}".to_owned()),
        ];
        let process = Command::new(env!("CARGO_BIN_EXE_briareus-gateway"))
            .env_clear()
            .envs(vars)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("built Gateway binary");
        let mut gateway = Self {
            process,
            home,
            port,
        };
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let start = Instant::now();
        loop {
            assert!(
                gateway.process.try_wait().unwrap().is_none(),
                "Gateway exited before readiness"
            );
            if let Ok(resp) = http
                .get(format!("http://127.0.0.1:{port}/health"))
                .header(header::HOST, PUBLIC_HOST)
                .send()
                .await
                && resp.status() == StatusCode::OK
            {
                return gateway;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "Gateway never became ready"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    fn request(
        &self,
        path: &str,
        bearer: Option<&str>,
        origin: &str,
        duplicate: bool,
        cookie: bool,
    ) -> tungstenite::http::Request<()> {
        let url = format!("ws://127.0.0.1:{}{path}", self.port);
        let mut request = url.into_client_request().unwrap();
        let headers = request.headers_mut();
        headers.insert(ws_header::HOST, HeaderValue::from_static(PUBLIC_HOST));
        headers.insert(ws_header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        let protocols = match bearer {
            Some(token) => format!(
                "briareus.v1, bearer.{token}{}",
                if duplicate { ", bearer.evil" } else { "" }
            ),
            None => "briareus.v1".to_owned(),
        };
        headers.insert(
            ws_header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_str(&protocols).unwrap(),
        );
        if cookie {
            headers.insert(
                ws_header::COOKIE,
                HeaderValue::from_static("browser-private-cookie"),
            );
        }
        request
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
async fn authenticated_websocket_relay_routes_frames_and_denies_unsafe_requests() {
    let issuer = Issuer::start().await;
    let panel = Panel::start().await;
    let gateway = Gateway::start(&issuer, &panel).await;
    let token = issuer.token(now() + 90);
    let routes = [
        ("/api/realtime", "/admin/api/realtime"),
        ("/api/browser/operator/ws", "/admin/api/browser/operator/ws"),
        (
            "/api/browser/cdp/page/tab-123",
            "/admin/api/browser/cdp/page/tab-123",
        ),
    ];
    for (path, upstream) in routes {
        let (mut socket, response) = tokio::time::timeout(
            Duration::from_secs(5),
            connect_async(gateway.request(path, Some(&token), PUBLIC_ORIGIN, false, true)),
        )
        .await
        .expect("WebSocket connect timed out")
        .expect("authorized Gateway WebSocket");
        assert_eq!(
            response
                .headers()
                .get(ws_header::SEC_WEBSOCKET_PROTOCOL)
                .unwrap(),
            "briareus.v1"
        );
        assert_eq!(
            socket.next().await.unwrap().unwrap().into_text().unwrap(),
            format!("private-upstream:{upstream}")
        );
        socket
            .send(Message::Text("text-fixture".into()))
            .await
            .unwrap();
        assert_eq!(
            socket.next().await.unwrap().unwrap().into_text().unwrap(),
            "text-fixture"
        );
        socket
            .send(Message::Binary(vec![1, 2, 255].into()))
            .await
            .unwrap();
        assert_eq!(
            socket.next().await.unwrap().unwrap().into_data().as_ref(),
            [1, 2, 255]
        );
        socket.close(None).await.unwrap();
    }

    let short = issuer.token(now() + 3);
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(5),
        connect_async(gateway.request("/api/realtime", Some(&short), PUBLIC_ORIGIN, false, false)),
    )
    .await
    .unwrap()
    .expect("short-lived token initial admission");
    assert!(
        socket
            .next()
            .await
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap()
            .contains("/admin/api/realtime")
    );
    let closed = tokio::time::timeout(Duration::from_secs(7), async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Close(frame))) => {
                    break frame.expect("explicit expiry close").code;
                }
                Some(Ok(_)) => {}
                other => panic!("expected authenticated expiry close: {other:?}"),
            }
        }
    })
    .await
    .expect("Gateway must close expired authorization");
    assert_eq!(u16::from(closed), 4401);

    for (path, token, origin, duplicate, expected) in [
        (
            "/api/realtime",
            None,
            PUBLIC_ORIGIN,
            false,
            StatusCode::UNAUTHORIZED,
        ),
        (
            "/api/realtime",
            Some(token.as_str()),
            "https://attacker.example",
            false,
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/realtime",
            Some(token.as_str()),
            PUBLIC_ORIGIN,
            true,
            StatusCode::UNAUTHORIZED,
        ),
        (
            "/api/browser/cdp/page/tab+invalid",
            Some(token.as_str()),
            PUBLIC_ORIGIN,
            false,
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let failure = tokio::time::timeout(
            Duration::from_secs(5),
            connect_async(gateway.request(path, token, origin, duplicate, false)),
        )
        .await
        .expect("invalid socket admission timed out")
        .expect_err("invalid browser socket was accepted");
        match failure {
            tungstenite::Error::Http(response) => assert_eq!(response.status(), expected, "{path}"),
            other => panic!("expected HTTP denial for {path}: {other:?}"),
        }
    }
}
