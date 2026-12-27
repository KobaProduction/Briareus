mod support;
use axum::{Router, body::Bytes, extract::State, http::StatusCode, routing::post};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::{Fixture, LOCAL_VALUE, Mcp, PANEL_TOKEN, PROVIDER_TOKEN, variables};
use tokio::time::{Duration, Instant, sleep};
fn parse(source: &str) -> Value {
    serde_json::from_str(source).unwrap()
}
fn base() -> Value {
    json!({"account_id":support::ACCOUNT_ID})
}
fn args(fields: Value) -> Value {
    let mut result = base();
    result
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    result
}
fn safe(result: &Value) {
    let text = result.to_string();
    for secret in [
        "omit-me",
        PROVIDER_TOKEN,
        LOCAL_VALUE,
        "secret with spaces",
        "synthetic-log-key",
        "synthetic-locked-value",
        "synthetic-shared-value",
        "synthetic-reference-value",
    ] {
        assert!(!text.contains(secret), "unexpected disclosure");
    }
}
async fn capture_otlp_logs(
    State(records): State<Arc<Mutex<Vec<Vec<u8>>>>>,
    body: Bytes,
) -> StatusCode {
    records.lock().unwrap().push(body.to_vec());
    StatusCode::OK
}

fn contains_bytes(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

async fn otlp_collector(
    records: Arc<Mutex<Vec<Vec<u8>>>>,
) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/v1/logs", post(capture_otlp_logs))
        .route("/v1/traces", post(|| async { StatusCode::OK }))
        .route("/v1/metrics", post(|| async { StatusCode::OK }))
        .with_state(records);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let collector = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (endpoint, collector)
}

fn confidential_deployments() -> Value {
    json!({
        "message": "synthetic-confidential-provider-message",
        "details": {"token": "synthetic-private-token"}
    })
}

async fn set_invalid_deployment_list(fixture: &Fixture) {
    fixture
        .update(|state| {
            state.deployment_list_override = Some(confidential_deployments());
        })
        .await;
}

async fn await_shape_diagnostic(records: &Arc<Mutex<Vec<Vec<u8>>>>) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let captured = records.lock().unwrap().clone();
        if let Some(record) = captured
            .iter()
            .find(|body| contains_bytes(body, "provider.response.observed_shape"))
        {
            return record.clone();
        }
        assert!(
            Instant::now() < deadline,
            "missing response-shape OTLP diagnostic"
        );
        sleep(Duration::from_millis(100)).await;
    }
}

fn assert_diagnostic_fields(diagnostic: &[u8]) {
    for field in [
        "provider.response.stage",
        "provider.response.expected_shape",
        "provider.response.observed_shape",
        "deployments.list",
        "array<object>",
        "object",
        "Rust Hand tool call failed",
        "InvalidResponse",
    ] {
        assert!(
            contains_bytes(diagnostic, field),
            "missing safe OTLP field: {field}"
        );
    }
}

fn assert_diagnostic_redaction(diagnostic: &[u8]) {
    for forbidden in [
        "synthetic-confidential-provider-message",
        "synthetic-private-token",
        PROVIDER_TOKEN,
        PANEL_TOKEN,
    ] {
        assert!(
            !contains_bytes(diagnostic, forbidden),
            "OTLP leaked provider content"
        );
    }
    assert_single_diagnostic_failure(diagnostic);
}

fn assert_single_diagnostic_failure(diagnostic: &[u8]) {
    let marker = b"Rust Hand tool call failed";
    let occurrences = diagnostic
        .windows(marker.len())
        .filter(|window| *window == marker)
        .count();
    assert_eq!(
        occurrences, 1,
        "an InvalidResponse must not generate duplicate tool error logs",
    );
}

#[tokio::test]
async fn invalid_response_emits_one_safe_correlated_otlp_diagnostic() {
    // Real MCP process and OTLP exporter, only isolated synthetic credentials.
    let records = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let (endpoint, collector) = otlp_collector(records.clone()).await;
    let fixture = Fixture::start_with_otel(&endpoint).await;
    let mut mcp = Mcp::connect(&fixture).await;
    set_invalid_deployment_list(&fixture).await;
    mcp.denied("coolify_list_deployments", base()).await;
    let diagnostic = await_shape_diagnostic(&records).await;
    assert_diagnostic_fields(&diagnostic);
    assert_diagnostic_redaction(&diagnostic);
    drop(mcp);
    drop(fixture);
    collector.abort();
}

async fn assert_confidential_deployment_rejected(fixture: &Fixture, mcp: &mut Mcp) {
    set_invalid_deployment_list(fixture).await;
    let text = mcp.denied("coolify_list_deployments", base()).await;
    assert!(text.contains("invalid"));
    assert!(!text.contains("synthetic-confidential-provider-message"));
    assert!(!text.contains("synthetic-private-token"));
}

async fn set_malformed_deployment_lists(fixture: &Fixture) {
    fixture
        .update(|state| {
            state.deployment_list_override =
                Some(json!([{"status": "running"}, "synthetic-secret-row"]));
            state.application_deployments_override =
                Some(json!({"deployments": "synthetic-private-string"}));
        })
        .await;
}

async fn assert_malformed_deployment_lists_rejected(fixture: &Fixture, mcp: &mut Mcp) {
    set_malformed_deployment_lists(fixture).await;
    let text = mcp.denied("coolify_list_deployments", base()).await;
    assert!(text.contains("invalid"));
    assert!(!text.contains("synthetic-secret-row"));
    let text = mcp
        .denied(
            "coolify_list_application_deployments",
            args(json!({"application_uuid":"app"})),
        )
        .await;
    assert!(text.contains("invalid"));
    assert!(!text.contains("synthetic-private-string"));
}

#[tokio::test]
async fn malformed_deployment_json_is_rejected_without_leaking_provider_data() {
    let fixture = Fixture::start().await;
    let mut mcp = Mcp::connect(&fixture).await;
    assert_confidential_deployment_rejected(&fixture, &mut mcp).await;
    assert_malformed_deployment_lists_rejected(&fixture, &mut mcp).await;
}

async fn assert_tool_catalog(mcp: &mut Mcp) {
    assert_eq!(mcp.info["serverInfo"]["name"], "coolify");
    assert_eq!(mcp.info["serverInfo"]["version"], "git-abcdef123456");
    let list = mcp.rpc("tools/list", json!({})).await;
    let mut expected = parse(include_str!("../src/tools.json"));
    let tools = expected.as_array_mut().unwrap();
    assert_eq!(tools.len(), 25);
    tools.push(json!(briareus_guidance::help::tool()));
    assert_eq!(list["tools"], expected);
}

fn resource_cases() -> [(&'static str, &'static str, &'static str); 3] {
    [
        (
            "resources/list",
            "resources",
            include_str!("../src/resources.json"),
        ),
        (
            "resources/templates/list",
            "resourceTemplates",
            include_str!("../src/resource_templates.json"),
        ),
        (
            "prompts/list",
            "prompts",
            include_str!("../src/prompts.json"),
        ),
    ]
}

async fn assert_resource_catalog(mcp: &mut Mcp) {
    for (method, field, expected) in resource_cases() {
        assert_eq!(mcp.rpc(method, json!({})).await[field], parse(expected));
    }
}

async fn assert_workflow_presentations(mcp: &mut Mcp, uri: Value) {
    let skill = include_str!("../src/skills/coolify-deployment-workflow/SKILL.md");
    let reply = mcp.success("read_project_workflow", json!({})).await;
    assert_eq!(reply["content"][0]["text"], skill);
    assert_eq!(reply["structuredContent"], json!({"result":skill}));
    let resource = mcp.rpc("resources/read", json!({"uri":uri})).await;
    assert_eq!(resource["contents"][0]["text"], skill);
    let prompt = mcp
        .rpc("prompts/get", json!({"name":"project_workflow"}))
        .await;
    assert!(
        prompt["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains(skill)
    );
}

async fn assert_workflow_skill(mcp: &mut Mcp) {
    let expected = parse(include_str!("../src/skill.json"));
    let skills = mcp.rpc("skills/list", json!({})).await;
    assert_eq!(skills["skills"], json!([expected]));
    let uri = expected["uri"].clone();
    assert_eq!(
        mcp.rpc("skills/get", json!({"uri":uri})).await["skill"],
        expected
    );
    assert_workflow_presentations(mcp, uri).await;
}

#[tokio::test]
async fn wire_catalog_and_workflow() {
    let fixture = Fixture::start().await;
    let mut mcp = Mcp::connect(&fixture).await;
    assert_tool_catalog(&mut mcp).await;
    assert_resource_catalog(&mut mcp).await;
    assert_workflow_skill(&mut mcp).await;
}
fn metadata_cases() -> Vec<(&'static str, Value)> {
    vec![
        ("sources", json!({})),
        ("connection", base()),
        ("current_team", base()),
        ("list_servers", base()),
        ("server_resources", args(json!({"server_uuid":"s"}))),
        ("list_applications", base()),
        ("list_services", base()),
        ("get_service", args(json!({"service_uuid":"svc"}))),
        ("get_application", args(json!({"uuid":"app"}))),
        (
            "application_storages",
            args(json!({"application_uuid":"app"})),
        ),
    ]
}

fn variable_read_cases() -> Vec<(&'static str, Value)> {
    vec![
        (
            "application_variables",
            args(json!({"application_uuid":"app"})),
        ),
        (
            "shared_variables",
            args(json!({"scope":"project",
            "project_uuid":"p","mode":"masked"})),
        ),
    ]
}

fn deployment_read_cases() -> Vec<(&'static str, Value)> {
    vec![
        ("list_deployments", base()),
        (
            "list_application_deployments",
            args(json!({"application_uuid":"app"})),
        ),
        ("get_deployment", args(json!({"uuid":"d"}))),
        ("get_deployment_logs", args(json!({"uuid":"d"}))),
        (
            "get_application_logs",
            args(json!({"application_uuid":"app","service_name":"web"})),
        ),
        (
            "get_service_logs",
            args(json!({"service_uuid":"svc","sub_service_name":"web"})),
        ),
    ]
}

fn sensitive_read_cases() -> Vec<(&'static str, Value)> {
    variable_read_cases()
        .into_iter()
        .chain(deployment_read_cases())
        .collect()
}

async fn assert_native_read_routes(mcp: &mut Mcp) {
    for (name, arguments) in metadata_cases().into_iter().chain(sensitive_read_cases()) {
        let result = mcp.success(&format!("coolify_{name}"), arguments).await;
        safe(&result);
        assert!(result["structuredContent"].is_object());
    }
}

async fn assert_shared_variable_scopes(mcp: &mut Mcp) {
    for fields in [
        json!({"scope":"team"}),
        json!({"scope":"environment","project_uuid":"p","environment_uuid":"e"}),
        json!({"scope":"server","server_uuid":"s"}),
    ] {
        safe(&mcp.success("coolify_shared_variables", args(fields)).await);
    }
}

async fn assert_confirmed_mutation(fixture: &Fixture, mcp: &mut Mcp, name: &str, field: &str) {
    let before = fixture.provider_count();
    let mut input = base();
    input[field] = json!("app");
    mcp.denied(name, input.clone()).await;
    assert_eq!(fixture.provider_count(), before);
    input["confirm"] = json!(true);
    let result = mcp.success(name, input).await;
    assert_eq!(result["structuredContent"]["state"], "submitted");
    assert_eq!(fixture.provider_count(), before + 1);
    safe(&result);
}

async fn assert_mutation_routes(fixture: &Fixture, mcp: &mut Mcp) {
    for (kind, field) in [
        ("application", "application_uuid"),
        ("service", "service_uuid"),
    ] {
        for action in ["restart", "deploy"] {
            assert_confirmed_mutation(fixture, mcp, &format!("coolify_{action}_{kind}"), field)
                .await;
        }
    }
}

fn assert_provider_routes(fixture: &Fixture) {
    let state = fixture.state.lock().unwrap();
    for (method, path) in [
        ("GET", "/api/v1/team/envs"),
        ("GET", "/api/v1/projects/p/environments/e/envs"),
        ("GET", "/api/v1/servers/s/envs"),
        ("POST", "/api/v1/applications/app/restart"),
        ("POST", "/api/v1/services/app/restart?latest=false"),
        ("POST", "/api/v1/deploy?uuid=app&force=false"),
    ] {
        assert!(
            state
                .requests
                .iter()
                .any(|(panel, m, p)| { !*panel && m.as_str() == method && p == path }),
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn safe_metadata_and_all_routes() {
    let fixture = Fixture::start().await;
    let mut mcp = Mcp::connect(&fixture).await;
    assert_native_read_routes(&mut mcp).await;
    assert_shared_variable_scopes(&mut mcp).await;
    assert_mutation_routes(&fixture, &mut mcp).await;
    assert_provider_routes(&fixture);
}
const PREP: &str = "coolify_prepare_application_variable_read";
const CONFIRM: &str = "coolify_confirm_application_variable_read";
async fn stage(mcp: &mut Mcp) -> Value {
    let staged = mcp
        .success(PREP, args(json!({"application_uuid":"app","key":"LOCAL"})))
        .await;
    assert!(!staged.to_string().contains(LOCAL_VALUE));
    staged["structuredContent"]["confirmation_token"].clone()
}
async fn assert_protected_variables_denied(mcp: &mut Mcp) {
    for key in ["LOCKED", "SHARED", "REFERENCE", "REDACTED"] {
        mcp.denied(PREP, args(json!({"application_uuid":"app","key":key})))
            .await;
    }
}

fn confirmed_read(token: Value) -> Value {
    args(json!({"application_uuid":"app","key":"LOCAL",
        "confirmation_token":token,"permission_confirmed":true,
        "purpose":"Synthetic isolated test approval"}))
}

async fn assert_confirmation_scope(mcp: &mut Mcp, confirm: &mut Value) {
    let mut invalid = confirm.clone();
    invalid["permission_confirmed"] = json!(false);
    mcp.denied(CONFIRM, invalid).await;
    let mut wrong = confirm.clone();
    wrong["application_uuid"] = json!("other");
    mcp.denied(CONFIRM, wrong).await;
    mcp.denied(CONFIRM, confirm.clone()).await;
    confirm["confirmation_token"] = stage(mcp).await;
    let reply = mcp.success(CONFIRM, confirm.clone()).await;
    assert_eq!(reply["structuredContent"]["value"], LOCAL_VALUE);
    mcp.denied(CONFIRM, confirm.clone()).await;
}

async fn change_confirmation_authority(fixture: &Fixture, rotate: bool) {
    fixture
        .update(|state| {
            if rotate {
                state.revision = "r2";
            } else {
                state.env_rows = json!([{"key":"LOCAL","value":LOCAL_VALUE,"is_locked":true}]);
            }
        })
        .await;
}

async fn restore_confirmation_authority(fixture: &Fixture) {
    fixture
        .update(|state| {
            state.revision = "r1";
            state.env_rows = variables();
        })
        .await;
}

async fn assert_rotated_confirmations(fixture: &Fixture, mcp: &mut Mcp, confirm: &mut Value) {
    for rotate in [false, true] {
        confirm["confirmation_token"] = stage(mcp).await;
        change_confirmation_authority(fixture, rotate).await;
        mcp.denied(CONFIRM, confirm.clone()).await;
        restore_confirmation_authority(fixture).await;
    }
}

fn permission_cases() -> Vec<(&'static str, Value, &'static str)> {
    vec![
        ("get_application", args(json!({"uuid":"app"})), "read"),
        (
            "get_application_logs",
            args(json!({"application_uuid":"app"})),
            "read:sensitive",
        ),
        (
            "deploy_application",
            args(json!({"application_uuid":"app","confirm":true})),
            "deploy",
        ),
    ]
}

async fn assert_provider_permission_errors(fixture: &Fixture, mcp: &mut Mcp) {
    for (name, input, permission) in permission_cases() {
        fixture.update(|state| state.status = 403).await;
        let text = mcp.denied(&format!("coolify_{name}"), input).await;
        assert!(text.contains(&format!("'{permission}'")));
        assert!(!text.contains("synthetic-error-body"));
    }
    for status in [401, 404, 500] {
        fixture.update(|state| state.status = status).await;
        let text = mcp
            .denied("coolify_get_application", args(json!({"uuid":"app"})))
            .await;
        assert!(text.contains(&status.to_string()));
    }
}

fn bad_log_inputs() -> Vec<(&'static str, Value)> {
    vec![
        (
            "get_application_logs",
            args(json!({"application_uuid":"app","lines":0})),
        ),
        (
            "get_application_logs",
            args(json!({"application_uuid":"app","offset":-1})),
        ),
    ]
}

fn bad_mutation_inputs() -> Vec<(&'static str, Value)> {
    vec![
        (
            "deploy_application",
            args(json!({"application_uuid":"app,other","confirm":true})),
        ),
        (
            "deploy_application",
            args(json!({"application_uuid":"app","confirm":true,"unexpected":true})),
        ),
        (
            "shared_variables",
            args(json!({"scope":"team","project_uuid":"p"})),
        ),
        ("get_application", args(json!({"uuid":".."}))),
    ]
}

fn malformed_inputs() -> Vec<(&'static str, Value)> {
    bad_log_inputs()
        .into_iter()
        .chain(bad_mutation_inputs())
        .collect()
}

async fn assert_invalid_inputs_do_not_call_provider(fixture: &Fixture, mcp: &mut Mcp) {
    fixture.update(|state| state.status = 200).await;
    let before = fixture.provider_count();
    for (name, input) in malformed_inputs() {
        mcp.denied(&format!("coolify_{name}"), input).await;
    }
    fixture.update(|state| state.enabled = false).await;
    mcp.denied(
        "coolify_application_variables",
        args(json!({"application_uuid":"app"})),
    )
    .await;
    assert_eq!(fixture.provider_count(), before);
    assert_eq!(
        fixture.panel_count(),
        0,
        "Coolify runtime must not ask Panel for accounts"
    );
}

async fn assert_no_panel_audit(fixture: &Fixture, token: &Value, confirm: &Value) {
    let audit = fixture.audit(0).await;
    assert_eq!(
        audit, "[]",
        "Gateway owns MCP audit, so no direct Panel batch is emitted"
    );
    for secret in [
        LOCAL_VALUE,
        token.as_str().unwrap(),
        confirm["confirmation_token"].as_str().unwrap(),
        PANEL_TOKEN,
        PROVIDER_TOKEN,
        "Synthetic isolated test approval",
        "synthetic-log-key",
    ] {
        assert!(!audit.contains(secret));
    }
}

#[tokio::test]
async fn confirmation_scope_replay_and_provider_errors() {
    let fixture = Fixture::start().await;
    let mut mcp = Mcp::connect(&fixture).await;
    assert_protected_variables_denied(&mut mcp).await;
    let token = stage(&mut mcp).await;
    let mut confirm = confirmed_read(token.clone());
    assert_confirmation_scope(&mut mcp, &mut confirm).await;
    assert_rotated_confirmations(&fixture, &mut mcp, &mut confirm).await;
    assert_provider_permission_errors(&fixture, &mut mcp).await;
    assert_invalid_inputs_do_not_call_provider(&fixture, &mut mcp).await;
    assert_no_panel_audit(&fixture, &token, &confirm).await;
}
