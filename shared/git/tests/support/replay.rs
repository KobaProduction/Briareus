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
    model::{CallToolRequestParams, GetPromptRequestParams, ReadResourceRequestParams},
    transport::streamable_http_client::{
        StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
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
    policy_enabled: AtomicBool,
    account_enabled: AtomicBool,
    account_requests: AtomicUsize,
    audit: Mutex<Vec<Value>>,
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
            let enabled = s.policy_enabled.load(Ordering::SeqCst);
            return json_response(
                json!({"local_first_guidance":!enabled,"remote_source_mutations_enabled":enabled,"local_git_transport_enabled":enabled}),
            );
        }
        if path == "/internal/events/batch" {
            assert_eq!(parts.method, "POST");
            let raw = to_bytes(body, 1024 * 1024).await.unwrap();
            let payload: Value = serde_json::from_slice(&raw).unwrap();
            s.audit
                .lock()
                .unwrap()
                .extend(payload["events"].as_array().unwrap().iter().cloned());
            return response(204, Value::Null, &Default::default());
        }
        if path == "/internal/accounts" {
            s.account_requests.fetch_add(1, Ordering::SeqCst);
            return json_response(
                json!({"accounts":[{"id":"fixture","alias":"fixture","provider":s.provider.id(),"auth_type":if s.provider==Provider::GitHub{"github_token"}else{"private_token"},"base_url":s.origin,"credential":"fixture-token","enabled":true,"verify_tls":true}],"count":1}),
            );
        }
        if path == "/internal/accounts/fixture/resolve" {
            s.account_requests.fetch_add(1, Ordering::SeqCst);
            return json_response(
                json!({"id":"fixture","alias":"fixture","provider":s.provider.id(),"auth_type":if s.provider==Provider::GitHub{"github_token"}else{"private_token"},
                "base_url":s.origin,"credential":"fixture-token","enabled":s.account_enabled.load(Ordering::SeqCst),"verify_tls":true}),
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
            policy_enabled: AtomicBool::new(true),
            account_enabled: AtomicBool::new(true),
            account_requests: AtomicUsize::new(0),
            audit: Mutex::new(Vec::new()),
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
        "{}: {}/{} provider wire contract cases passed",
        provider.id(),
        total - failures.len(),
        total
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The baseline records the public MCP contract, not executable retired code.
/// Exercise the real provider adapter with dynamic Panel policy and audit.
pub async fn surface<P: SourceControlProvider + 'static>(
    provider: Provider,
    make: impl Fn(&str) -> P,
    catalog: &str,
    workflow: &str,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(Fixture {
        provider,
        origin: origin.clone(),
        pending: Mutex::new(VecDeque::new()),
        differences: Mutex::new(Vec::new()),
        policy_enabled: AtomicBool::new(true),
        account_enabled: AtomicBool::new(true),
        account_requests: AtomicUsize::new(0),
        audit: Mutex::new(Vec::new()),
    });
    let router = Router::new().fallback(handler).with_state(state.clone());
    let upstream = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let audit = AuditReporter::start(
        &origin,
        "fixture-panel",
        AuditReporterConfig {
            enabled: true,
            queue_capacity: 64,
        },
    )
    .unwrap();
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
        SourceControl::new(
            PanelAccountDirectory::new(&origin, "fixture-panel", provider.id()).unwrap(),
            make(&origin),
        )
        .unwrap(),
        audit.clone(),
        telemetry,
    )
    .with_policy(PolicyClient::new(&origin, "fixture-panel").unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
    let router = private_mcp_router(
        mcp,
        ServiceIdentity::new(provider.id(), provider.id(), "svc").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = ()
        .serve(StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(uri).reinit_on_expired_session(false),
        ))
        .await
        .unwrap();
    let expected: Value = serde_json::from_str(workflow).unwrap();
    let baseline: Value = serde_json::from_str(catalog).unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let expected_tools = baseline["tools"]
        .as_array()
        .unwrap()
        .iter()
        .chain(expected["tools"].as_array().unwrap());
    let expected_map: std::collections::BTreeMap<_, _> = expected_tools
        .map(|v| (v["name"].as_str().unwrap(), v.clone()))
        .collect();
    let actual_map: std::collections::BTreeMap<_, _> = tools
        .iter()
        .map(|t| (t.name.as_ref(), serde_json::to_value(t).unwrap()))
        .collect();
    assert_eq!(actual_map, expected_map);
    assert_eq!(
        serde_json::to_value(client.list_all_resources().await.unwrap()).unwrap(),
        expected["resources"]
    );
    assert_eq!(
        serde_json::to_value(client.list_all_resource_templates().await.unwrap()).unwrap(),
        expected["templates"]
    );
    assert_eq!(
        serde_json::to_value(client.list_all_prompts().await.unwrap()).unwrap(),
        expected["prompts"]
    );
    for (uri, contents) in expected["contents"].as_object().unwrap() {
        let result = client
            .read_resource(ReadResourceRequestParams::new(uri))
            .await
            .unwrap();
        assert_eq!(&serde_json::to_value(result.contents).unwrap(), contents);
    }
    let result = client
        .call_tool(CallToolRequestParams::new("read_project_workflow"))
        .await
        .unwrap();
    assert_eq!(
        result.structured_content.as_ref(),
        Some(&expected["workflow"])
    );
    assert_eq!(
        serde_json::to_value(&result.content[0]).unwrap()["text"],
        expected["text"]
    );
    let prompt = client
        .get_prompt(GetPromptRequestParams::new("project_workflow"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(prompt.messages).unwrap(),
        expected["prompt"]["messages"]
    );
    assert_eq!(
        prompt.description.as_deref(),
        expected["prompt"]["description"].as_str()
    );
    assert!(
        client
            .read_resource(ReadResourceRequestParams::new(format!(
                "skill://{}-repository-workflow/../../Cargo.toml",
                provider.id()
            )))
            .await
            .is_err()
    );
    let accounts = client
        .call_tool(CallToolRequestParams::new("accounts"))
        .await
        .unwrap();
    assert!(!accounts.is_error.unwrap_or(false));
    let public = accounts.structured_content.unwrap();
    assert_eq!(public["count"], 2);
    assert!(!public.to_string().contains("fixture-token"));
    state.policy_enabled.store(false, Ordering::SeqCst);
    let updated = client.list_all_tools().await.unwrap();
    let find = |v: &[rmcp::model::Tool]| {
        v.iter()
            .find(|t| t.name == "create_branch")
            .unwrap()
            .description
            .clone()
    };
    assert_ne!(find(&tools), find(&updated));
    let before = state.account_requests.load(Ordering::SeqCst);
    for (name, args) in [
        (
            "create_branch",
            json!({"account_id":"fixture","repository":"team/repo","branch":"feature"}),
        ),
        (
            "authorize_local_git",
            json!({"account_id":"fixture","repository":"team/repo","destination":"projects/repo"}),
        ),
        (
            "push_local_git",
            json!({"account_id":"fixture","repository":"team/repo","destination":"projects/repo"}),
        ),
    ] {
        let reply = client
            .call_tool(
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert!(
            reply.is_error.unwrap_or(false),
            "{name} bypassed live policy"
        );
    }
    assert_eq!(state.account_requests.load(Ordering::SeqCst), before);
    state.account_enabled.store(false, Ordering::SeqCst);
    let (name, args) = match provider {
        Provider::GitHub => (
            "get_file",
            json!({"account_id":"fixture","repository":"team/repo","path":"file.txt"}),
        ),
        Provider::GitLab => (
            "project_status",
            json!({"account_id":"fixture","project":"team/repo"}),
        ),
    };
    let denied = client
        .call_tool(
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert!(denied.is_error.unwrap_or(false));
    assert!(state.differences.lock().unwrap().is_empty());
    assert!(audit.flush(Duration::from_secs(3)).await);
    let events = state.audit.lock().unwrap().clone();
    assert_eq!(audit.status().accepted_events, events.len() as u64);
    assert!(
        events
            .iter()
            .any(|e| e["tool"] == "accounts" && e["status"] == "success")
    );
    assert!(
        events
            .iter()
            .any(|e| e["tool"] == "create_branch" && e["status"] == "error")
    );
    assert!(
        events
            .iter()
            .any(|e| e["tool"] == name && e["status"] == "error")
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("fixture-token")
    );
    client.cancel().await.unwrap();
    server.abort();
    upstream.abort();
}
