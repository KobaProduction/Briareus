//! Isolated Ghidra HTTP owner. No MCP transport or user projects.
use super::*;
use axum::extract::{OriginalUri, Query, State};
use std::collections::HashMap;

pub(super) fn routes(provider: ProviderFixture) -> Router {
    Router::new()
        .route("/internal/ghidra/v1/projects", get(get_owner))
        .route("/internal/ghidra/v1/worker-heap", get(get_owner))
        .route("/internal/ghidra/v1/job-capacity", get(get_owner))
        .route("/internal/ghidra/v1/project", post(post_owner))
        .route("/internal/ghidra/v1/project-session", post(post_owner))
        .route("/internal/ghidra/v1/project-jobs", post(post_owner))
        .route(
            "/internal/ghidra/v1/project-statistics",
            post(statistics_owner),
        )
        .route("/internal/ghidra/v1/editor/read", post(post_owner))
        .route("/internal/ghidra/v1/commands/{action}", post(post_owner))
        .route(
            "/internal/ghidra/v1/native-commands/{action}",
            post(post_owner),
        )
        .with_state(provider)
}

async fn get_owner(
    State(p): State<ProviderFixture>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Query(args): Query<HashMap<String, String>>,
) -> Response {
    if !super::bootstrap::service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let path = uri.path().strip_prefix("/internal/ghidra/v1/").unwrap();
    let args = query_args(path, args);
    p.calls
        .lock()
        .await
        .push((format!("private_{path}"), args.clone()));
    let value = match path {
        "projects" => p.tool_result("list_projects", &args).await.unwrap(),
        "worker-heap" => p.tool_result("worker_heap_settings", &args).await.unwrap(),
        "job-capacity" => json!({"identity_limit":123}),
        _ => unreachable!(),
    };
    Json(value).into_response()
}

fn query_args(path: &str, args: HashMap<String, String>) -> Value {
    if path == "worker-heap" {
        json!({"worker_index":args.get("worker_index").and_then(|v| v.parse::<u32>().ok())})
    } else {
        json!(args)
    }
}

fn session(id: &Value) -> Value {
    let state = if id == "ghp_closed" {
        "available"
    } else {
        "active"
    };
    json!({"session":state,"project_id":id,"session_generation":"confirmed","running":id=="ghp_busy",
        "autosave_pending":false,"autosave_status":"idle"})
}

async fn project(p: &ProviderFixture, args: &Value) -> Value {
    let id = &args["project_id"];
    let mut programs = p.tool_result("list_open_programs", args).await.unwrap()["programs"].clone();
    if id == "ghp_closed" || id == "ghp_busy" || id == "ghp_refreshing" || id == "ghp_unknown" {
        programs = json!([]);
    }
    let warnings = if id == "ghp_unknown" {
        json!(["programs_unavailable"])
    } else {
        json!([])
    };
    json!({"session":session(id),"programs":programs,"warnings":warnings,
        "programs_refreshing":id=="ghp_refreshing",
        "files":{"files":[],"folders":[]},"folder":args["folder"],"cached":id=="ghp_busy"})
}

async fn statistics_owner(
    State(p): State<ProviderFixture>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Response {
    if !super::bootstrap::service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    p.calls
        .lock()
        .await
        .push(("private_project-statistics".into(), args.clone()));
    if args["project_id"] == "ghp_closed" {
        return StatusCode::CONFLICT.into_response();
    }
    let mut snapshot = p.tool_result("project_statistics", &args).await.unwrap();
    snapshot["completed_copies"] = json!({"incoming":4,"outgoing":2,"incomplete":false});
    Json(snapshot).into_response()
}

async fn post_owner(
    State(p): State<ProviderFixture>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Response {
    if !super::bootstrap::service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let path = uri.path().strip_prefix("/internal/ghidra/v1/").unwrap();
    p.calls
        .lock()
        .await
        .push((format!("private_{path}"), args.clone()));
    if let Some(status) = release_failure(path, &args) {
        return status.into_response();
    }
    let value = match owner_value(&p, path, &args).await {
        Some(value) => value,
        None => return StatusCode::BAD_GATEWAY.into_response(),
    };
    Json(value).into_response()
}

fn release_failure(path: &str, args: &Value) -> Option<StatusCode> {
    if path != "commands/release-session" {
        return None;
    }
    match args["project_id"].as_str() {
        Some("ghp_unsaved" | "ghp_protected") => Some(StatusCode::UNPROCESSABLE_ENTITY),
        Some("ghp_busy") => Some(StatusCode::CONFLICT),
        _ => None,
    }
}

fn fixture_command(command: &str) -> String {
    match command {
        "release-session" => "release_project_session",
        "set-idle-timeout" => "set_project_idle_timeout",
        "session-settings" => "project_session_settings",
        "set-worker-heap" => "set_worker_max_heap_mb",
        "start-project-analysis" => "start_project_analysis_job",
        "cancel-job" => "job_cancel",
        other => return other.replace('-', "_"),
    }
    .into()
}

async fn owner_value(p: &ProviderFixture, path: &str, args: &Value) -> Option<Value> {
    if let Some(command) = path.strip_prefix("commands/") {
        return p.tool_result(&fixture_command(command), args).await;
    }
    if let Some(command) = path.strip_prefix("native-commands/") {
        return p.tool_result(command, args).await;
    }
    match path {
        "project-session" => Some(session(&args["project_id"])),
        "project" => Some(project(p, args).await),
        "project-jobs" => p.tool_result("job_list", args).await,
        "editor/read" => {
            let op = args["operation"].as_str()?;
            p.tool_result(op, &args["arguments"]).await
        }
        _ => None,
    }
}

pub(super) async fn check_retired_coverage(f: &Fixture) {
    let req = f.req(
        reqwest::Method::GET,
        "/analysis/projects/ghp_fixture/coverage?program=fixture.elf",
    );
    assert_eq!(req.send().await.unwrap().status(), StatusCode::NOT_FOUND);
}

async fn assert_owner_read_values(f: &Fixture) {
    for url in ["/analysis", "/analysis?refresh=true"] {
        let list = f.get(url).await;
        assert_eq!(list["overview"]["projects"][0]["project_id"], "ghp_fixture");
        assert_eq!(list["meta"]["stale"], false);
    }
    let folder = f.get("/analysis/projects/ghp_busy?folder=%2FBoot").await;
    assert_eq!(folder["session"]["running"], true);
    assert_eq!(folder["cached"], true);
    assert_eq!(
        f.get("/analysis/projects/ghp_busy/save-status").await["autosave_status"],
        "idle"
    );
    assert_owner_capacity(f).await;
}

async fn assert_owner_capacity(f: &Fixture) {
    assert_eq!(
        f.get("/analysis/projects/ghp_busy/jobs").await["journal_healthy"],
        true
    );
    assert_eq!(
        f.get("/analysis/jobs/capacity").await["identity_limit"],
        123
    );
    assert_eq!(f.get("/analysis/workers/0/heap").await["max_heap_mb"], 4096);
}

async fn assert_owner_no_mcp_calls(f: &Fixture) {
    let req = f.req(
        reqwest::Method::GET,
        "/analysis/projects/ghp_closed/statistics",
    );
    assert_eq!(req.send().await.unwrap().status(), StatusCode::CONFLICT);
    assert!(
        f.provider
            .calls
            .lock()
            .await
            .iter()
            .all(|(name, _)| name.starts_with("private_"))
    );
}

async fn seed_overview(f: &Fixture) -> Value {
    use crate::snapshots::OVERVIEW;
    let snapshots = &f.admin.snapshots;
    snapshots
        .ensure(OVERVIEW, "reverse_overview", json!({}), 30)
        .await
        .unwrap();
    let mut previous = f.get("/analysis").await["overview"].clone();
    previous["projects"][0]["session"] = json!("available");
    snapshots.success(OVERVIEW, previous.clone()).await.unwrap();
    previous
}

async fn manual_refresh(f: &Fixture, previous: &Value) -> Value {
    use crate::snapshots::OVERVIEW;
    let snapshots = &f.admin.snapshots;
    assert!(snapshots.claim(OVERVIEW, 0).await.unwrap());
    let latest = f.get("/analysis?refresh=true").await;
    assert_eq!(latest["overview"]["projects"][0]["session"], "active");
    let (unchanged, meta) = snapshots.view(OVERVIEW).await.unwrap();
    assert_eq!(&unchanged, previous);
    assert_eq!(meta["status"], "refreshing");
    assert!(!snapshots.claim(OVERVIEW, 0).await.unwrap());
    latest
}

async fn finish_refresh(f: &Fixture, previous: Value, latest: Value) {
    use crate::{runtime_reconciliation::refresh_ghidra_overview_once, snapshots::OVERVIEW};
    let snapshots = &f.admin.snapshots;
    // The earlier claim finishes with its older observed state. A subsequent
    // refresh must see the difference and notify both subscribers exactly once.
    snapshots.success(OVERVIEW, previous).await.unwrap();
    f.get("/analysis?refresh=true").await;
    refresh_ghidra_overview_once(&f.admin, 0).await;
    refresh_ghidra_overview_once(&f.admin, 0).await;
    assert_eq!(
        snapshots.view(OVERVIEW).await.unwrap().0,
        latest["overview"]
    );
}

#[tokio::test]
async fn ghidra_manual_refresh_preserves_claim_and_sibling_notifications() {
    let f = Fixture::start_with_gateway().await;
    let previous = seed_overview(&f).await;
    let events = &f.admin.core.events;
    let mut tabs = [events.subscribe(), events.subscribe()];

    let latest = manual_refresh(&f, &previous).await;
    finish_refresh(&f, previous, latest).await;
    for tab in &mut tabs {
        let event = tab.try_recv().unwrap();
        assert_eq!(event.topic, "management.events");
        assert_eq!(event.kind, "analysis.overview.changed");
        assert!(tab.try_recv().is_err());
    }
}

#[tokio::test]
async fn ghidra_owner_reads_work_during_mcp_outage() {
    let f = Fixture::start_with_gateway().await;
    f.active.lock().await.remove("ghidra");
    assert_owner_read_values(&f).await;
    assert_owner_no_mcp_calls(&f).await;
}

#[tokio::test]
async fn ghidra_owner_reads_bind_editor_to_session_and_file() {
    let f = Fixture::start_with_gateway().await;
    let url = "/analysis/projects/ghp_fixture/program/function?program=%2FBoot%2Fprogram.bin&address=ram%3A00000010&metadata=true&file_id=first&session_generation=";
    let current = f.get(&format!("{url}s1")).await;
    assert_eq!(current["name"], "sum");
    let stale = f.req(reqwest::Method::GET, &format!("{url}s2"));
    assert_eq!(stale.send().await.unwrap().status(), StatusCode::CONFLICT);
    let calls = f.provider.calls.lock().await;
    assert_eq!(calls.len(), 2);
    for ((name, args), expected) in calls.iter().zip(["s1", "s2"]) {
        assert_eq!(name, "private_editor/read");
        assert_eq!(args["operation"], "get_function_by_address");
        assert_eq!(args["file_id"], "first");
        assert_eq!(args["session_generation"], expected);
    }
}
