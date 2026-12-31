use super::*;
#[test]
fn in_memory_credentials_are_distinct_and_well_formed() {
    let c = Credentials::new();
    assert_eq!(c.csrf.len(), 43);
    assert!(c.caller.starts_with("briareus-session."));
    assert_ne!(c.csrf, c.service);
}
#[tokio::test]
async fn policy_revisions_are_checked_before_persisting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("policy.json");
    let p = Policy::core_read_only();
    persist_policy(&path, &p).unwrap();
    assert_eq!(load_policy(&path).unwrap().revision, 1);
    assert_eq!(load_policy(&path).unwrap().published_tools().len(), 35);
    let mut p = p;
    p.revision = 2;
    persist_policy(&path, &p).unwrap();
    assert_eq!(load_policy(&path).unwrap().revision, 2);
}

async fn request(
    app: &Router,
    csrf: Option<&str>,
    method: axum::http::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Response {
    let mut builder = axum::http::Request::builder().method(method).uri(path);
    if let Some(token) = csrf {
        builder = builder.header("X-Briareus-CSRF", token);
    }
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let bytes = body.map_or_else(Vec::new, |value| serde_json::to_vec(&value).unwrap());
    app.clone()
        .oneshot(builder.body(axum::body::Body::from(bytes)).unwrap())
        .await
        .unwrap()
}
async fn assert_session_guard(app: &Router, path: &str) {
    let denied = request(app, None, axum::http::Method::GET, path, None).await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let invalid = request(app, Some("invalid"), axum::http::Method::GET, path, None).await;
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
}

async fn read_grafana_policy(app: &Router, csrf: &str, path: &str) -> serde_json::Value {
    let initial = request(app, Some(csrf), axum::http::Method::GET, path, None).await;
    assert_eq!(initial.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(initial.into_body(), 262144)
        .await
        .unwrap();
    let current: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(current["revision"], 1);
    assert_eq!(current["published_tools"].as_array().unwrap().len(), 35);
    current
}

fn grafana_policy_update(current: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "revision":1,"enabled_categories":current["enabled_categories"],
        "default_write_permission":"ask",
        "inline_approval_enabled":current["inline_approval_enabled"],
        "inline_approval_minutes":current["inline_approval_minutes"],
        "write_permissions":current["write_permissions"],
        "disabled_tools":current["disabled_tools"]
    })
}

async fn assert_saved_policy(
    app: &Router,
    csrf: &str,
    path: &str,
    update: &serde_json::Value,
    disk: &Path,
) {
    let saved = request(
        app,
        Some(csrf),
        axum::http::Method::PUT,
        path,
        Some(update.clone()),
    )
    .await;
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(load_policy(disk).unwrap().revision, 2);
    assert_eq!(
        load_policy(disk).unwrap().default_write_permission,
        briareus_grafana_policy::WritePermission::Ask
    );
}

async fn assert_stale_policy(
    app: &Router,
    csrf: &str,
    path: &str,
    update: serde_json::Value,
    disk: &Path,
) {
    let stale = request(app, Some(csrf), axum::http::Method::PUT, path, Some(update)).await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(load_policy(disk).unwrap().revision, 2);
}

async fn diagnostics_test_app() -> (tempfile::TempDir, Router, Arc<Credentials>, Arc<DemoAudit>) {
    let dir = tempfile::tempdir().unwrap();
    let credentials = Arc::new(Credentials::new());
    let audit = Arc::new(DemoAudit::default());
    let origin = "http://127.0.0.1:18080";
    let admin = local_admin(dir.path(), &credentials, audit.clone(), origin)
        .await
        .unwrap();
    let app = local_api_routes(admin, credentials.clone(), audit.clone(), origin.into())
        .await
        .unwrap();
    (dir, app, credentials, audit)
}

#[tokio::test]
async fn local_proxy_preserves_single_project_path_parameter() {
    let (_dir, app, credentials, _) = diagnostics_test_app().await;
    let path = "/api/analysis/projects/ghp_0123456789abcdef01234567?folder=%2F";
    assert_session_guard(&app, path).await;
    let response = request(
        &app,
        Some(&credentials.csrf),
        axum::http::Method::GET,
        path,
        None,
    )
    .await;
    // The test Hand is offline. The request must reach the handler.
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

async fn diagnostic_status(app: &Router, csrf: Option<&str>, action: &str) -> StatusCode {
    request(
        app,
        csrf,
        axum::http::Method::POST,
        "/api/local-ui/diagnostics",
        Some(json!(action)),
    )
    .await
    .status()
}

#[tokio::test]
async fn full_app_diagnostics_control_requires_csrf() {
    let (_dir, app, credentials, _audit) = diagnostics_test_app().await;
    assert_eq!(
        diagnostic_status(&app, None, "complete_latest").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        diagnostic_status(&app, Some("wrong"), "complete_latest").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        diagnostic_status(&app, Some(&credentials.csrf), "complete_latest").await,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn full_app_diagnostics_reconcile_gateway_state() {
    let (_dir, app, credentials, audit) = diagnostics_test_app().await;
    let csrf = Some(credentials.csrf.as_str());
    assert_eq!(demo_calls(&audit)[0]["phase"], "processing");
    assert_eq!(
        diagnostic_status(&app, csrf, "complete_latest").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(demo_calls(&audit)[0]["phase"], "finished");
    assert_eq!(
        diagnostic_status(&app, csrf, "reset").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(demo_calls(&audit)[0]["phase"], "processing");
}

#[tokio::test]
async fn full_app_diagnostics_gateway_unavailable_and_reset() {
    let (_dir, app, credentials, audit) = diagnostics_test_app().await;
    let csrf = Some(credentials.csrf.as_str());
    assert_eq!(
        diagnostic_status(&app, csrf, "gateway_unavailable").await,
        StatusCode::NO_CONTENT
    );
    assert!(audit.unavailable.load(Ordering::Acquire));
    assert_eq!(
        diagnostic_status(&app, csrf, "reset").await,
        StatusCode::NO_CONTENT
    );
    assert!(!audit.unavailable.load(Ordering::Acquire));
}

#[tokio::test]
async fn real_local_api_requires_session_and_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let credentials = Arc::new(Credentials::new());
    let origin = "http://127.0.0.1:18080";
    let audit = Arc::new(DemoAudit::default());
    let admin = local_admin(dir.path(), &credentials, audit.clone(), origin)
        .await
        .unwrap();
    let app = local_api_routes(admin, credentials.clone(), audit, origin.into())
        .await
        .unwrap();
    let path = "/api/settings/grafana";
    assert_session_guard(&app, path).await;
    let csrf = credentials.csrf.as_str();
    let current = read_grafana_policy(&app, csrf, path).await;
    let update = grafana_policy_update(&current);
    let disk = dir.path().join("grafana-policy.json");
    assert_saved_policy(&app, csrf, path, &update, &disk).await;
    assert_stale_policy(&app, csrf, path, update, &disk).await;
}

#[test]
fn local_ghidra_owner_is_loopback_and_uses_its_own_credential() {
    let directory = Directory::fixture(Arc::new(Mutex::new(BTreeSet::new())));
    let mut hands = Hands::fixture(directory, "http://127.0.0.1:9/mcp");
    let default = ServiceToken::new("fixture").unwrap();
    assert!(std::ptr::eq(hands.ghidra_token(&default), &default));
    let port = std::num::NonZeroU16::new(18086).unwrap();
    assert!(hands.use_local_ghidra(port, "").is_err());
    hands.use_local_ghidra(port, "owner").unwrap();
    assert_eq!(
        hands.ghidra_admin.as_str(),
        "http://127.0.0.1:18086/internal/ghidra/v1/"
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        "Bearer owner".parse().unwrap(),
    );
    assert!(hands.ghidra_token(&default).authorize(&headers).is_ok());
    assert!(default.authorize(&headers).is_err());
}
