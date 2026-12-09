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

#[tokio::test]
async fn invalid_response_emits_one_safe_correlated_otlp_diagnostic() {
    // Real native MCP binary + real OTLP/HTTP protobuf exporter, backed by an
    // isolated localhost collector. No live Coolify API or secrets involved.
    let records = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let app = Router::new()
        .route("/v1/logs", post(capture_otlp_logs))
        .route("/v1/traces", post(|| async { StatusCode::OK }))
        .route("/v1/metrics", post(|| async { StatusCode::OK }))
        .with_state(records.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let collector = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let fixture = Fixture::start_with_otel(&endpoint).await;
    let mut mcp = Mcp::connect(&fixture).await;
    fixture
        .update(|s| {
            s.deployment_list_override = Some(json!({
                "message": "synthetic-confidential-provider-message",
                "details": {"token": "synthetic-private-token"}
            }));
        })
        .await;
    mcp.denied("coolify_list_deployments", base()).await;
    let deadline = Instant::now() + Duration::from_secs(8);
    let diagnostics = loop {
        let captured = records.lock().unwrap().clone();
        if let Some(record) = captured
            .iter()
            .find(|body| contains_bytes(body, "provider.response.observed_shape"))
        {
            break record.clone();
        }
        assert!(
            Instant::now() < deadline,
            "missing response-shape OTLP diagnostic"
        );
        sleep(Duration::from_millis(100)).await;
    };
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
            contains_bytes(&diagnostics, field),
            "missing safe OTLP field: {field}"
        );
    }
    for forbidden in [
        "synthetic-confidential-provider-message",
        "synthetic-private-token",
        PROVIDER_TOKEN,
        PANEL_TOKEN,
    ] {
        assert!(
            !contains_bytes(&diagnostics, forbidden),
            "OTLP leaked provider content"
        );
    }
    assert_eq!(
        diagnostics
            .windows("Rust Hand tool call failed".len())
            .filter(|window| *window == b"Rust Hand tool call failed")
            .count(),
        1,
        "an InvalidResponse must not generate duplicate tool error logs",
    );
    drop(mcp);
    drop(fixture);
    collector.abort();
}

#[tokio::test]
async fn malformed_deployment_json_is_rejected_without_leaking_provider_data() {
    let fixture = Fixture::start().await;
    let mut mcp = Mcp::connect(&fixture).await;
    fixture
        .update(|s| {
            s.deployment_list_override = Some(json!({
                "message": "synthetic-confidential-provider-message",
                "details": {"token": "synthetic-private-token"}
            }));
        })
        .await;
    let text = mcp.denied("coolify_list_deployments", base()).await;
    assert!(text.contains("invalid"));
    assert!(!text.contains("synthetic-confidential-provider-message"));
    assert!(!text.contains("synthetic-private-token"));

    fixture
        .update(|s| {
            s.deployment_list_override =
                Some(json!([{"status": "running"}, "synthetic-secret-row"]));
            s.application_deployments_override =
                Some(json!({"deployments": "synthetic-private-string"}));
        })
        .await;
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
async fn wire_catalog_and_workflow() {
    let fixture = Fixture::start().await;
    let mut mcp = Mcp::connect(&fixture).await;
    assert_eq!(mcp.info["serverInfo"]["name"], "coolify");
    assert_eq!(mcp.info["serverInfo"]["version"], "git-abcdef123456");
    let list = mcp.rpc("tools/list", json!({})).await;
    assert_eq!(list["tools"], parse(include_str!("../src/tools.json")));
    assert_eq!(list["tools"].as_array().unwrap().len(), 25);
    for (method, field, expected) in [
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
    ] {
        assert_eq!(mcp.rpc(method, json!({})).await[field], parse(expected));
    }
    let expected = parse(include_str!("../src/skill.json"));
    let skills = mcp.rpc("skills/list", json!({})).await;
    assert_eq!(skills["skills"], json!([expected]));
    let uri = expected["uri"].clone();
    assert_eq!(
        mcp.rpc("skills/get", json!({"uri":uri})).await["skill"],
        expected
    );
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
#[tokio::test]
async fn safe_metadata_and_all_routes() {
    let fixture = Fixture::start().await;
    let mut mcp = Mcp::connect(&fixture).await;
    for (name, arguments) in [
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
        (
            "application_variables",
            args(json!({"application_uuid":"app"})),
        ),
        (
            "shared_variables",
            args(json!({"scope":"project","project_uuid":"p","mode":"masked"})),
        ),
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
    ] {
        let result = mcp.success(&format!("coolify_{name}"), arguments).await;
        safe(&result);
        assert!(result["structuredContent"].is_object());
    }
    for fields in [
        json!({"scope":"team"}),
        json!({"scope":"environment","project_uuid":"p","environment_uuid":"e"}),
        json!({"scope":"server","server_uuid":"s"}),
    ] {
        safe(&mcp.success("coolify_shared_variables", args(fields)).await);
    }
    for (kind, field) in [
        ("application", "application_uuid"),
        ("service", "service_uuid"),
    ] {
        for action in ["restart", "deploy"] {
            let name = format!("coolify_{action}_{kind}");
            let before = fixture.provider_count();
            let mut input = base();
            input[field] = json!("app");
            mcp.denied(&name, input.clone()).await;
            assert_eq!(fixture.provider_count(), before);
            input["confirm"] = json!(true);
            let result = mcp.success(&name, input).await;
            assert_eq!(result["structuredContent"]["state"], "submitted");
            assert_eq!(fixture.provider_count(), before + 1);
            safe(&result);
        }
    }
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
                .any(|(panel, m, p)| !*panel && m.as_str() == method && p == path),
            "{method} {path}"
        );
    }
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
#[tokio::test]
async fn confirmation_scope_replay_and_provider_errors() {
    let fixture = Fixture::start().await;
    let mut mcp = Mcp::connect(&fixture).await;
    for key in ["LOCKED", "SHARED", "REFERENCE", "REDACTED"] {
        mcp.denied(PREP, args(json!({"application_uuid":"app","key":key})))
            .await;
    }
    let token = stage(&mut mcp).await;
    let mut confirm = args(
        json!({"application_uuid":"app","key":"LOCAL","confirmation_token":token,"permission_confirmed":true,"purpose":"Synthetic isolated test approval"}),
    );
    let mut invalid = confirm.clone();
    invalid["permission_confirmed"] = json!(false);
    mcp.denied(CONFIRM, invalid).await;
    let mut wrong = confirm.clone();
    wrong["application_uuid"] = json!("other");
    mcp.denied(CONFIRM, wrong).await;
    mcp.denied(CONFIRM, confirm.clone()).await;
    confirm["confirmation_token"] = stage(&mut mcp).await;
    let reply = mcp.success(CONFIRM, confirm.clone()).await;
    assert_eq!(reply["structuredContent"]["value"], LOCAL_VALUE);
    mcp.denied(CONFIRM, confirm.clone()).await;
    for rotate in [false, true] {
        confirm["confirmation_token"] = stage(&mut mcp).await;
        fixture
            .update(|s| {
                if rotate {
                    s.revision = "r2"
                } else {
                    s.env_rows = json!([{"key":"LOCAL","value":LOCAL_VALUE,"is_locked":true}])
                }
            })
            .await;
        mcp.denied(CONFIRM, confirm.clone()).await;
        fixture
            .update(|s| {
                s.revision = "r1";
                s.env_rows = variables();
            })
            .await;
    }
    let app = args(json!({"application_uuid":"app"}));
    for (name, input, permission) in [
        ("get_application", args(json!({"uuid":"app"})), "read"),
        ("get_application_logs", app.clone(), "read:sensitive"),
        (
            "deploy_application",
            args(json!({"application_uuid":"app","confirm":true})),
            "deploy",
        ),
    ] {
        fixture.update(|s| s.status = 403).await;
        let text = mcp.denied(&format!("coolify_{name}"), input).await;
        assert!(text.contains(&format!("'{permission}'")));
        assert!(!text.contains("synthetic-error-body"));
    }
    for status in [401, 404, 500] {
        fixture.update(|s| s.status = status).await;
        let text = mcp
            .denied("coolify_get_application", args(json!({"uuid":"app"})))
            .await;
        assert!(text.contains(&status.to_string()));
    }
    fixture.update(|s| s.status = 200).await;
    let before = fixture.provider_count();
    for (name, input) in [
        (
            "get_application_logs",
            args(json!({"application_uuid":"app","lines":0})),
        ),
        (
            "get_application_logs",
            args(json!({"application_uuid":"app","offset":-1})),
        ),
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
    ] {
        mcp.denied(&format!("coolify_{name}"), input).await;
    }
    fixture.update(|s| s.enabled = false).await;
    mcp.denied("coolify_application_variables", app).await;
    assert_eq!(fixture.provider_count(), before);
    assert_eq!(
        fixture.panel_count(),
        0,
        "Coolify runtime must not ask Panel for accounts"
    );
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
