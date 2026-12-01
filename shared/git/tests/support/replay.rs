use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    response::Response,
};
use briareus_git::{
    application::{SourceControl, SourceControlProvider},
    domain::Provider,
    mcp::SourceControlMcp,
    policy::PolicyClient,
};
use briareus_hand_core::{
    AuditReporter, AuditReporterConfig, PanelAccountDirectory, ServiceIdentity, Telemetry,
    TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use rmcp::{
    ServiceExt,
    model::CallToolRequestParams,
    transport::streamable_http_client::{
        StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Deserialize)]
struct Case {
    tool: String,
    arguments: Value,
    requests: Vec<Exchange>,
    expected: Value,
}
#[derive(Deserialize)]
struct Exchange {
    method: String,
    path: String,
    query: String,
    payload: Option<Value>,
    response: Reply,
}
#[derive(Deserialize)]
struct Reply {
    body: Value,
    status: u16,
    headers: std::collections::BTreeMap<String, String>,
}
struct Fixture {
    provider: Provider,
    origin: String,
    pending: Mutex<VecDeque<Exchange>>,
    differences: Mutex<Vec<String>>,
}
fn response(
    status: u16,
    body: Value,
    headers: &std::collections::BTreeMap<String, String>,
) -> Response {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder
        .body(if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        })
        .unwrap()
}
fn json_response(body: Value) -> Response {
    response(
        200,
        body,
        &std::collections::BTreeMap::from([("content-type".into(), "application/json".into())]),
    )
}
fn query(raw: &str) -> Vec<(String, String)> {
    let url = reqwest::Url::parse(&format!("http://example.test/?{raw}")).unwrap();
    let mut pairs = url.query_pairs().into_owned().collect::<Vec<_>>();
    pairs.sort();
    pairs
}
async fn handler(State(s): State<Arc<Fixture>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    if path.starts_with("/internal/") {
        assert_eq!(parts.headers["authorization"], "Bearer fixture-panel");
        if path.starts_with("/internal/runtime-settings/") {
            return json_response(
                json!({"local_first_guidance":false,"remote_source_mutations_enabled":true,"local_git_transport_enabled":true}),
            );
        }
        if path == "/internal/accounts/fixture/resolve" {
            return json_response(
                json!({"id":"fixture","alias":"fixture","provider":s.provider.id(),"auth_type":if s.provider==Provider::GitHub{"github_token"}else{"private_token"},
                "base_url":s.origin,"credential":"fixture-token","enabled":true,"verify_tls":true}),
            );
        }
        return response(
            404,
            json!({"message":"unknown panel route"}),
            &Default::default(),
        );
    }
    let raw = to_bytes(body, 1024 * 1024).await.unwrap();
    let payload: Option<Value> = if raw.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&raw).unwrap())
    };
    let expected = s.pending.lock().unwrap().pop_front();
    let Some(e) = expected else {
        s.differences
            .lock()
            .unwrap()
            .push(format!("unexpected {} {}", parts.method, path));
        return response(
            500,
            json!({"message":"unexpected request"}),
            &Default::default(),
        );
    };
    let method = parts.method.as_str();
    let q = parts.uri.query().unwrap_or_default();
    if method != e.method || path != e.path || query(q) != query(&e.query) || payload != e.payload {
        s.differences.lock().unwrap().push(format!(
            "request mismatch: expected {} {}?{} {:?}, actual {} {}?{} {:?}",
            e.method, e.path, e.query, e.payload, method, path, q, payload
        ));
        return response(
            500,
            json!({"message":"request mismatch"}),
            &Default::default(),
        );
    }
    let auth = if s.provider == Provider::GitHub {
        parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            == Some("Bearer fixture-token")
    } else {
        parts
            .headers
            .get("private-token")
            .and_then(|v| v.to_str().ok())
            == Some("fixture-token")
    };
    if !auth {
        s.differences
            .lock()
            .unwrap()
            .push("selected account transport authentication mismatch".into());
        return response(
            401,
            json!({"message":"fixture auth mismatch"}),
            &Default::default(),
        );
    }
    response(e.response.status, e.response.body, &e.response.headers)
}
pub async fn replay<P: SourceControlProvider + 'static>(
    provider: Provider,
    make: impl Fn(&str) -> P,
    source: &str,
) {
    let cases: Vec<Case> = serde_json::from_str(source).unwrap();
    let mut failures = Vec::new();
    let total = cases.len();
    for case in cases {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Fixture {
            provider,
            origin: origin.clone(),
            pending: Mutex::new(case.requests.into()),
            differences: Mutex::new(Vec::new()),
        });
        let router = Router::new().fallback(handler).with_state(state.clone());
        let upstream = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let directory =
            PanelAccountDirectory::new(&origin, "fixture-panel", provider.id()).unwrap();
        let audit = AuditReporter::start("", "", AuditReporterConfig::default()).unwrap();
        let telemetry = Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "fixture".into(),
            scope: provider.id().into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap();
        let mcp = SourceControlMcp::new(
            SourceControl::new(directory, make(&origin)).unwrap(),
            audit,
            telemetry,
        )
        .with_policy(PolicyClient::new(&origin, "fixture-panel").unwrap());
        let identity = ServiceIdentity::new(provider.id(), provider.id(), "svc").unwrap();
        let router = private_mcp_router(
            mcp,
            identity,
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = ()
            .serve(StreamableHttpClientTransport::from_config(
                StreamableHttpClientTransportConfig::with_uri(uri).reinit_on_expired_session(false),
            ))
            .await
            .unwrap();
        let reply = client
            .call_tool(
                CallToolRequestParams::new(case.tool.clone())
                    .with_arguments(case.arguments.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        let mut differences = std::mem::take(&mut *state.differences.lock().unwrap());
        let left = state.pending.lock().unwrap().len();
        if left != 0 {
            differences.push(format!("{left} upstream calls not made"));
        }
        if reply.is_error.unwrap_or(false) {
            differences.push(format!("MCP error: {:?}", reply.content));
        } else if reply.structured_content.as_ref() != Some(&case.expected) {
            differences.push(format!(
                "output mismatch: expected {} actual {}",
                case.expected,
                reply.structured_content.unwrap_or(Value::Null)
            ));
        }
        if !differences.is_empty() {
            failures.push(format!("{}: {}", case.tool, differences.join("; ")));
        }
        client.cancel().await.unwrap();
        server.abort();
        upstream.abort();
    }
    println!(
        "{}: {}/{} Python behavioral reference cases passed",
        provider.id(),
        total - failures.len(),
        total
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
