//! Real loopback HTTP/MCP/WebSocket integration. No production service or data.
use crate::{
    accounts::Accounts,
    admin::AdminState,
    crypto::CredentialCipher,
    database::{Database, DatabaseSettings},
    dependencies::{Directory, Hands},
    events::Events,
    files::Files,
    frontend_telemetry::Telemetry,
    identity::{GatewayIdentity, ServiceToken},
    internal::InternalState,
    policies::Policies,
    runtime,
    snapshots::Snapshots,
};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_service_discovery_rs::ServiceIdentity;
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

use crate::schema_fixture;

const ORIGIN: &str = "https://panel.fixture.test";
const TOKEN: &str = "fixture-user";
const SKILL_PANEL_TOKEN: &str = "briareus-session.fixture";
const SERVICE: &str = "fixture-service";
const API: &str = "/admin/api";

type ActiveHands = Arc<Mutex<BTreeSet<String>>>;
type ProviderCalls = Arc<Mutex<Vec<(String, Value)>>>;

#[derive(Clone, Default)]
struct ProviderFixture {
    calls: ProviderCalls,
    idle: Arc<Mutex<f64>>,
}

async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}
struct Fixture {
    root: tempfile::TempDir,
    db: Database,
    admin: AdminState,
    base: String,
    http: Client,
    active: ActiveHands,
    provider: ProviderFixture,
    skills_store: briareus_skills_registry::SkillStore,
    gateway_records: Arc<Mutex<Vec<Value>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

async fn migrate_fixture_schema(db: &Database) {
    db.migrate().await.unwrap();
    schema_fixture::restore_compat_tables(db).await;
}

async fn fixture_database(root: &std::path::Path) -> Database {
    let db = Database::connect(DatabaseSettings::Sqlite(root.join("db.sqlite")))
        .await
        .unwrap();
    migrate_fixture_schema(&db).await;
    db
}

impl Fixture {
    async fn start() -> Self {
        Self::start_at(None).await
    }
    async fn start_with_gateway() -> Self {
        let f = Self::start().await;
        f.prime_gateway().await;
        f
    }
    async fn prime_gateway(&self) {
        self.admin
            .publish(
                "gateway.calls",
                "snapshot",
                json!({"version":1,"records":[],"total_calls":0,"limit":100}),
            )
            .await;
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{API}{path}", self.base))
            .bearer_auth(if path.starts_with("/skills/") {
                SKILL_PANEL_TOKEN
            } else {
                TOKEN
            })
            .header("Origin", ORIGIN)
    }
    async fn get(&self, path: &str) -> Value {
        let r = self.req(reqwest::Method::GET, path).send().await.unwrap();
        let status = r.status();
        let body = r.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    }
    async fn mutate(
        &self,
        method: reqwest::Method,
        path: &str,
        payload: Value,
        status: StatusCode,
    ) -> Value {
        let r = self.req(method, path).json(&payload).send().await.unwrap();
        let actual = r.status();
        let body = r.text().await.unwrap();
        assert_eq!(actual, status, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    }
    async fn ws(
        &self,
        token: &str,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let mut req = format!(
            "{}/admin/api/realtime",
            self.base.replace("http://", "ws://")
        )
        .into_client_request()
        .unwrap();
        req.headers_mut().insert("origin", ORIGIN.parse().unwrap());
        req.headers_mut().insert(
            "sec-websocket-protocol",
            format!("briareus.v1, bearer.{token}").parse().unwrap(),
        );
        let (ws, r) = connect_async(req).await.unwrap();
        assert_eq!(r.headers()["sec-websocket-protocol"], "briareus.v1");
        ws
    }

    // The Gateways' authorized node-wide projection is synthetic here; the
    // API must never store these events in the retired Panel audit table.
    async fn publish_gateway_call(&self, tool: &str) {
        let mut records = self.gateway_records.lock().await;
        let id = (records.len() + 1) as u64;
        records.push(json!({"id":id,"service":"fixture","tool":tool,"phase":"finished","mcp_outcome":"succeeded","http_status":200,"occurred_at_ms":1000,"duration_ms":0.1}));
        let value = json!({"version":1,"records":records.clone(),"total_calls":id,"limit":100,"scan_limited":false,"has_more":false,"next_before":null});
        drop(records);
        self.admin.publish("gateway.calls", "snapshot", value).await;
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
async fn read_ws(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    let m = tokio::time::timeout(Duration::from_secs(8), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(m.to_text().unwrap()).unwrap()
}

async fn retired_calls_routes_are_unavailable(f: &Fixture) {
    for (method, path) in [
        (reqwest::Method::GET, "/calls"),
        (reqwest::Method::GET, "/calls?limit=2"),
        (reqwest::Method::GET, "/calls/stream"),
        (reqwest::Method::GET, "/calls/obsolete"),
        (reqwest::Method::DELETE, "/calls"),
        (reqwest::Method::DELETE, "/calls/obsolete"),
        (reqwest::Method::POST, "/settings/cleanup-logs"),
    ] {
        let response = f.req(method, path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

type FixtureSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn subscribe_gateway_calls(ws: &mut FixtureSocket, subscription: &str) {
    ws.send(Message::Text(subscription.to_owned().into()))
        .await
        .unwrap();
    assert_eq!(read_ws(ws).await["type"], "subscribed");
}

async fn assert_gateway_realtime_ready(f: &Fixture, ws: &mut FixtureSocket, subscription: &str) {
    assert_eq!(read_ws(ws).await["type"], "ready");
    f.prime_gateway().await;
    subscribe_gateway_calls(ws, subscription).await;
    assert_eq!(read_ws(ws).await["type"], "snapshot");
}

/// Exercised by Server's real isolated wire fixture. This test never accepts
/// production destinations or credentials.
#[tokio::test]
#[ignore = "requires the disposable native Server HTTP fixture"]
async fn server_panel_wire() {
    server_wire::run().await;
}

#[tokio::test]
async fn admin_hand_calls_files_coverage_and_realtime() {
    hands::verify_administration().await;
}

mod accounts;
mod analysis_jobs;
mod bootstrap;
mod editor;
mod editor_live;
mod fanout;
mod ghidra_reads;
mod hands;
mod provider;
mod server_wire;
mod sessions;
mod settings;
mod skills;
mod statistics;
mod workbench;

async fn assert_external_appium_route_rejected(
    fixture: &Fixture,
    method: reqwest::Method,
    path: &str,
) {
    let response = fixture
        .http
        .request(method, format!("{}{API}{path}", fixture.base))
        .bearer_auth(TOKEN)
        .header("Origin", ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
}

#[tokio::test]
async fn appium_registry_admin_denies_external_mcp_bearers_before_private_provider_access() {
    let fixture = Fixture::start().await;
    for (method, path) in [
        (reqwest::Method::GET, "/appium/profiles"),
        (reqwest::Method::PUT, "/appium/profiles"),
        (
            reqwest::Method::GET,
            "/appium/profiles/check?profile_id=android-test",
        ),
    ] {
        assert_external_appium_route_rejected(&fixture, method, path).await;
    }
}

#[tokio::test]
async fn admin_ghidra_queue_queries_and_cancels_through_owner() {
    let f = Fixture::start_with_gateway().await;
    let page = f.get("/analysis/projects/ghp_fixture/jobs?offset=0").await;
    assert_eq!(page["project_id"], "ghp_fixture");
    assert_eq!(page["journal_healthy"], true);
    f.mutate(
        reqwest::Method::POST,
        "/analysis/jobs/ffbb8855-aefa-45c1-8c4b-5ba304c4d93b/cancel",
        json!({}),
        StatusCode::OK,
    )
    .await;
}
