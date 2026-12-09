//! Explicit administrative operations, not a generic user-controlled MCP proxy.
use crate::{
    admin::{AdminState, ApiError},
    appium_admin::{
        ManagementClient, Snapshot as AppiumSnapshot, Status as AppiumStatus,
        Update as AppiumUpdate, VerifyCandidate as AppiumVerifyCandidate,
        VerifyResult as AppiumVerifyResult,
    },
    playwright_admin,
    snapshots::{self, CoverageParameters, OVERVIEW},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    handler::Handler,
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn routes() -> Router<AdminState> {
    appium_routes()
        .merge(terminal_analysis_routes())
        .merge(browser_routes())
}
fn appium_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/appium/profiles",
            get(appium_profiles).put(update_appium_profiles),
        )
        .route(
            "/admin/api/appium/profiles/check",
            get(check_appium_profile),
        )
        .route(
            "/admin/api/appium/profiles/verify",
            post(verify_appium_profile),
        )
}
fn terminal_analysis_routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/terminal", get(terminal))
        .route("/admin/api/terminal/build-cache", get(build_cache))
        .route(
            "/admin/api/terminal/build-cache/prune",
            get(preview_build_cache).post(prune_build_cache),
        )
        .route("/admin/api/terminal/jobs/{id}", get(job).delete(delete_job))
        .route("/admin/api/terminal/jobs/{id}/cancel", post(cancel_job))
        .route("/admin/api/terminal/jobs/cleanup", post(cleanup_jobs))
        .route(
            "/admin/api/terminal/workspaces/{id}",
            axum::routing::delete(delete_workspace),
        )
        .route("/admin/api/analysis", get(analysis))
        .route("/admin/api/analysis/projects", post(create_project))
        .route(
            "/admin/api/analysis/projects/{id}",
            get(project).delete(delete_project),
        )
        .route("/admin/api/analysis/projects/{id}/open", post(open_project))
        .route(
            "/admin/api/analysis/projects/{id}/release",
            post(release_project),
        )
        .route("/admin/api/analysis/projects/{id}/coverage", get(coverage))
        .route("/admin/api/analysis/workers", get(workers))
        .route(
            "/admin/api/analysis/workers/{index}",
            get(worker).put(set_worker),
        )
        .route(
            "/admin/api/analysis/workers/{index}/heap",
            get(heap).put(set_heap),
        )
        .route(
            "/admin/api/analysis/workers/{index}/hard-stop",
            post(hard_stop),
        )
        .route(
            "/admin/api/analysis/workers/{index}/start",
            post(start_worker),
        )
        .route(
            "/admin/api/analysis/workers/{index}/clear-queue",
            post(clear_queue),
        )
        .route(
            "/admin/api/analysis/workers/{index}/recover",
            post(recover_worker),
        )
}
fn browser_routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/browser/state", get(browser_state))
        .route("/admin/api/browser/theme", put(theme))
        .route("/admin/api/browser/tabs/policy", put(tabs))
        .route("/admin/api/browser/viewport", put(viewport))
        .route("/admin/api/browser/remote-debug", post(debug))
        .route("/admin/api/browser/hard-stop", post(browser_stop))
        .route("/admin/api/browser/restart", post(browser_restart))
        .route(
            "/admin/api/browser/sessions",
            get(managed_sessions).put(
                update_managed_sessions.layer(axum::extract::DefaultBodyLimit::max(1024 * 1024)),
            ),
        )
        .route(
            "/admin/api/browser/sessions/creation-policy",
            put(update_creation_policy),
        )
        .route(
            "/admin/api/browser/sessions/runtime",
            get(managed_sessions_runtime),
        )
        .route(
            "/admin/api/browser/sessions/lease-policy",
            put(update_browser_lease_policy),
        )
        .route(
            "/admin/api/browser/sessions/creation-window",
            post(update_creation_window),
        )
        .route(
            "/admin/api/browser/sessions/{id}",
            get(managed_session)
                .put(update_managed_session)
                .delete(delete_managed_session),
        )
        .route(
            "/admin/api/browser/sessions/{id}/pages",
            get(managed_session_pages),
        )
}

fn object(v: Value) -> Result<Value, ApiError> {
    if v.is_object() {
        Ok(v)
    } else {
        Err(ApiError::provider())
    }
}
fn array(v: &Value, key: &str) -> Result<Value, ApiError> {
    v.get(key)
        .filter(|v| v.is_array())
        .cloned()
        .ok_or_else(ApiError::provider)
}
fn valid_id(id: &str) -> Result<(), ApiError> {
    if id.is_empty() || id.len() > 4096 || id.chars().any(char::is_control) {
        Err(ApiError::bad("invalid identifier"))
    } else {
        Ok(())
    }
}
async fn change(
    s: &AdminState,
    owner: &str,
    tool: &str,
    args: Value,
    topic: &str,
    event: &str,
) -> Result<Json<Value>, ApiError> {
    let result = object(s.hands.call(owner, tool, args).await?)?;
    s.publish(topic, event, result.clone()).await;
    Ok(Json(result))
}
async fn build_cache(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(object(
        s.hands
            .call("server", "build_cache_status", json!({}))
            .await?,
    )?))
}
async fn preview_build_cache(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(object(
        s.hands
            .call("server", "build_cache_prune", json!({"apply":false}))
            .await?,
    )?))
}
async fn prune_build_cache(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "server",
        "build_cache_prune",
        json!({"apply":true}),
        "management.events",
        "terminal.build-cache.pruned",
    )
    .await
}
async fn terminal(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let (status, workspaces, jobs) = tokio::try_join!(
        s.hands.call("server", "terminal_status", json!({})),
        s.hands.call("server", "workspace_list", json!({})),
        s.hands.call("server", "job_list", json!({}))
    )?;
    Ok(Json(
        json!({"status":object(status)?,"workspaces":array(&workspaces,"workspaces")?,"jobs":array(&jobs,"jobs")?}),
    ))
}
async fn job(State(s): State<AdminState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    let job = object(
        s.hands
            .call("server", "job_status", json!({"job_id":id}))
            .await?,
    )?;
    let size = job["output_bytes"]
        .as_u64()
        .ok_or_else(ApiError::provider)?;
    let tail=s.hands.call("server","job_read",json!({"job_id":id,"cursor":size.saturating_sub(16384),"max_bytes":16384,"wait_seconds":0})).await?;
    Ok(Json(json!({"job":job,"tail":object(tail)?})))
}
async fn cancel_job(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "server",
        "job_cancel",
        json!({"job_id":id,"grace_seconds":2}),
        "management.events",
        "terminal.job.cancelled",
    )
    .await
}
async fn delete_job(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "server",
        "job_delete",
        json!({"job_id":id}),
        "management.events",
        "terminal.job.deleted",
    )
    .await
}
async fn delete_workspace(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "server",
        "workspace_delete",
        json!({"workspace_id":id,"force":false}),
        "management.events",
        "terminal.workspace.deleted",
    )
    .await
}
fn hours() -> i32 {
    168
}
#[derive(Deserialize)]
struct Cleanup {
    #[serde(default = "hours")]
    older_than_hours: i32,
}
async fn cleanup_jobs(
    State(s): State<AdminState>,
    Query(q): Query<Cleanup>,
) -> Result<Json<Value>, ApiError> {
    if !(0..=87600).contains(&q.older_than_hours) {
        return Err(ApiError::validation("invalid cleanup age"));
    }
    change(
        &s,
        "server",
        "job_cleanup",
        json!({"older_than_hours":q.older_than_hours,"dry_run":false,"limit":1000}),
        "management.events",
        "terminal.jobs.cleaned",
    )
    .await
}
async fn analysis(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let (overview, meta) = s.snapshots.view(OVERVIEW).await?;
    Ok(Json(json!({"overview":overview,"meta":meta})))
}
fn root() -> String {
    "/".into()
}
#[derive(Deserialize)]
struct Folder {
    #[serde(default = "root")]
    folder: String,
}
async fn project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(q): Query<Folder>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    let session = object(
        s.hands
            .call(
                "analysis-g",
                "project_session_info",
                json!({"project_id":id}),
            )
            .await?,
    )?;
    let (files, programs) = if session["session"] == "active" {
        let (files, p) = tokio::try_join!(
            s.hands.call(
                "analysis-g",
                "list_project_files",
                json!({"project_id":id,"folder":q.folder})
            ),
            s.hands.call(
                "analysis-g",
                "list_active_programs",
                json!({"project_id":id})
            )
        )?;
        let programs = if p.is_array() {
            p
        } else {
            p.get("programs")
                .or_else(|| p.get("open_programs"))
                .filter(|v| v.is_array())
                .cloned()
                .ok_or_else(ApiError::provider)?
        };
        (object(files)?, programs)
    } else {
        (json!({}), json!([]))
    };
    Ok(Json(
        json!({"session":session,"files":files,"programs":programs,"folder":q.folder}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProject {
    name: String,
    #[serde(default)]
    parent_dir: String,
}
async fn create_project(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<CreateProject>,
) -> Result<Json<Value>, ApiError> {
    if p.name.is_empty() || p.name.chars().count() > 255 {
        return Err(ApiError::validation("invalid project name"));
    }
    change(
        &s,
        "analysis-g",
        "create_project",
        json!({"name":p.name,"parent_dir":p.parent_dir}),
        "management.events",
        "analysis.project.created",
    )
    .await
}
async fn open_project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "analysis-g",
        "open_project",
        json!({"project_id":id}),
        "management.events",
        "analysis.project.opened",
    )
    .await
}
async fn release_project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "analysis-g",
        "release_project_session",
        json!({"project_id":id,"close_project":true}),
        "management.events",
        "analysis.project.released",
    )
    .await
}
async fn delete_project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "analysis-g",
        "delete_project",
        json!({"project_id":id}),
        "management.events",
        "analysis.project.deleted",
    )
    .await
}
async fn workers(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let v = snapshots::overview(&s.hands).await?;
    let workers = array(&v, "workers")?;
    Ok(Json(
        json!({"count":workers.as_array().unwrap().len(),"workers":workers}),
    ))
}
async fn worker_state(s: &AdminState, index: u32) -> Result<Value, ApiError> {
    let v = snapshots::overview(&s.hands).await?;
    v["workers"]
        .as_array()
        .and_then(|v| {
            v.iter()
                .find(|w| w["worker_index"].as_u64() == Some(u64::from(index)))
        })
        .cloned()
        .ok_or_else(|| ApiError::not_found("worker not found"))
}
async fn worker(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(worker_state(&s, index).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enabled {
    enabled: bool,
}
async fn set_worker(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    crate::admin::Input(p): crate::admin::Input<Enabled>,
) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "analysis-g",
        "set_worker_enabled",
        json!({"worker_index":index,"enabled":p.enabled,"close_project":!p.enabled}),
        "management.events",
        "analysis.worker.routing_changed",
    )
    .await
}
async fn heap(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(object(
        s.hands
            .call(
                "analysis-g",
                "worker_heap_settings",
                json!({"worker_index":index}),
            )
            .await?,
    )?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Heap {
    max_heap_mb: u32,
}
async fn set_heap(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    crate::admin::Input(p): crate::admin::Input<Heap>,
) -> Result<Json<Value>, ApiError> {
    if !(128..=32768).contains(&p.max_heap_mb) {
        return Err(ApiError::validation("invalid heap size"));
    }
    change(
        &s,
        "analysis-g",
        "set_worker_max_heap_mb",
        json!({"worker_index":index,"max_heap_mb":p.max_heap_mb}),
        "management.events",
        "analysis.worker.heap_updated",
    )
    .await
}
async fn hard_stop(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "analysis-g",
        "hard_stop_worker",
        json!({"worker_index":index}),
        "management.events",
        "analysis.worker.hard_stopped",
    )
    .await
}
async fn start_worker(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "analysis-g",
        "start_worker",
        json!({"worker_index":index}),
        "management.events",
        "analysis.worker.started",
    )
    .await
}
async fn worker_operation(
    s: &AdminState,
    index: u32,
    op: &str,
    tool: &str,
    args: Value,
) -> Result<Json<Value>, ApiError> {
    let result = object(s.hands.call("analysis-g", tool, args).await?)?;
    let worker = worker_state(s, index).await?;
    let response = json!({"operation":op,"result":result,"worker":worker});
    s.publish(
        "management.events",
        &format!("analysis.worker.{op}"),
        response.clone(),
    )
    .await;
    Ok(Json(response))
}
async fn clear_queue(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    worker_operation(
        &s,
        index,
        "clear_queue",
        "clear_worker_queue",
        json!({"worker_index":index}),
    )
    .await
}
fn recover_timeout() -> f64 {
    4.0
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recover {
    #[serde(default = "recover_timeout")]
    timeout_seconds: f64,
}
async fn recover_worker(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    crate::admin::Input(p): crate::admin::Input<Recover>,
) -> Result<Json<Value>, ApiError> {
    if !p.timeout_seconds.is_finite() || !(1.0..=30.0).contains(&p.timeout_seconds) {
        return Err(ApiError::validation("invalid recovery timeout"));
    }
    worker_operation(
        &s,
        index,
        "recover",
        "recover_worker",
        json!({"worker_index":index,"timeout_seconds":p.timeout_seconds}),
    )
    .await
}
#[derive(Deserialize)]
struct Coverage {
    program: String,
    #[serde(default)]
    full: bool,
}
async fn coverage(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(q): Query<Coverage>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&q.program)?;
    let p = CoverageParameters {
        project_id: id,
        program: q.program,
        full: q.full,
    };
    let key = snapshots::coverage_key(&p);
    s.snapshots
        .ensure(
            &key,
            "reverse_coverage",
            json!(p),
            if p.full { 1800 } else { 600 },
        )
        .await?;
    s.coverage_wake.notify_one();
    let (coverage, meta) = s.snapshots.view(&key).await?;
    Ok(Json(json!({"coverage":coverage,"meta":meta})))
}
pub async fn browser_value(s: &AdminState) -> Result<Value, ApiError> {
    object(s.hands.call("browser", "browser_status", json!({})).await?)
}
async fn browser_state(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(browser_value(&s).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Theme {
    color_scheme: String,
}
async fn theme(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<Theme>,
) -> Result<Json<Value>, ApiError> {
    if !matches!(p.color_scheme.as_str(), "system" | "light" | "dark") {
        return Err(ApiError::validation("invalid color scheme"));
    }
    change(
        &s,
        "browser",
        "browser_set_theme",
        json!({"color_scheme":p.color_scheme}),
        "browser.runtime",
        "theme.changed",
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tabs {
    max_tabs: u32,
    idle_close_enabled: bool,
    idle_timeout_seconds: u32,
}
async fn tabs(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<Tabs>,
) -> Result<Json<Value>, ApiError> {
    if !(1..=100).contains(&p.max_tabs) || !(30..=86400).contains(&p.idle_timeout_seconds) {
        return Err(ApiError::validation("invalid tab policy"));
    }
    change(&s,"browser","browser_set_tab_policy",json!({"max_tabs":p.max_tabs,"idle_close_enabled":p.idle_close_enabled,"idle_timeout_seconds":p.idle_timeout_seconds}),"browser.runtime","tabs.policy.changed").await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Viewport {
    page_id: String,
    width: u32,
    height: u32,
}
async fn viewport(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<Viewport>,
) -> Result<Json<Value>, ApiError> {
    if p.page_id.is_empty()
        || p.page_id.len() > 255
        || !(320..=7680).contains(&p.width)
        || !(240..=4320).contains(&p.height)
    {
        return Err(ApiError::validation("invalid viewport"));
    }
    change(
        &s,
        "browser",
        "browser_set_viewport",
        json!({"page_id":p.page_id,"width":p.width,"height":p.height}),
        "browser.runtime",
        "viewport.changed",
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DebugPage {
    page_id: String,
}
async fn debug(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<DebugPage>,
) -> Result<Json<Value>, ApiError> {
    if p.page_id.is_empty() || p.page_id.len() > 255 {
        return Err(ApiError::validation("invalid page identifier"));
    }
    let mut result = object(
        s.hands
            .call(
                "browser",
                "browser_debug_target",
                json!({"page_id":p.page_id}),
            )
            .await?,
    )?;
    let target = result["target_id"]
        .as_str()
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 255
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
        .ok_or_else(ApiError::provider)?
        .to_owned();
    result["websocket_path"] = json!(format!("/api/browser/cdp/page/{target}"));
    result["protocol"] = json!("briareus.v1");
    s.publish(
        "browser.runtime",
        "remote_debug.issued",
        json!({"page_id":p.page_id,"target_id":target}),
    )
    .await;
    Ok(Json(result))
}
async fn browser_stop(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "browser",
        "browser_hard_stop",
        json!({}),
        "management.events",
        "browser.runtime.hard_stopped",
    )
    .await
}
async fn browser_restart(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "browser",
        "browser_restart",
        json!({}),
        "management.events",
        "browser.runtime.restarted",
    )
    .await
}
async fn managed_sessions(
    State(s): State<AdminState>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(playwright_admin::read(&s.core.token).await?))
}
async fn managed_sessions_runtime(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        playwright_admin::runtime_sessions(&s.core.token).await?,
    ))
}
async fn update_managed_sessions(
    State(s): State<AdminState>,
    crate::admin::Input(config): crate::admin::Input<playwright_admin::Configuration>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(playwright_admin::update(&s.core.token, config).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreationAccessChange {
    revision: i32,
    enabled: bool,
}
async fn update_creation_policy(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<CreationAccessChange>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(
        playwright_admin::creation_policy(&s.core.token, input.revision, input.enabled).await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserLeasePolicyChange {
    revision: i32,
    policy: playwright_admin::BrowserLeasePolicy,
}
async fn update_browser_lease_policy(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<BrowserLeasePolicyChange>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(
        playwright_admin::lease_policy(&s.core.token, input.revision, input.policy).await?,
    ))
}
async fn update_creation_window(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<CreationAccessChange>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(
        playwright_admin::creation_window(&s.core.token, input.revision, input.enabled).await?,
    ))
}
async fn managed_session(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<playwright_admin::Session>, ApiError> {
    Ok(Json(playwright_admin::session(&s.core.token, &id).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateManagedSession {
    revision: i32,
    session: playwright_admin::Session,
}
async fn update_managed_session(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(args): crate::admin::Input<UpdateManagedSession>,
) -> Result<Json<playwright_admin::Session>, ApiError> {
    Ok(Json(
        playwright_admin::update_session(&s.core.token, &id, args.revision, args.session).await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteManagedSession {
    revision: i32,
}
async fn delete_managed_session(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(args): crate::admin::Input<DeleteManagedSession>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        playwright_admin::delete_session(&s.core.token, &id, args.revision).await?,
    ))
}
async fn managed_session_pages(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(playwright_admin::pages(&s.core.token, &id).await?))
}

// The panel edits Appium-owned PostgreSQL state over a fixed private bearer
// endpoint. The Hand remains operational when both panel applications stop.
async fn appium_profiles(State(s): State<AdminState>) -> Result<Json<AppiumSnapshot>, ApiError> {
    Ok(Json(ManagementClient::new(&s.core.token)?.read().await?))
}
async fn update_appium_profiles(
    State(s): State<AdminState>,
    crate::admin::Input(update): crate::admin::Input<AppiumUpdate>,
) -> Result<Json<AppiumSnapshot>, ApiError> {
    let snapshot = ManagementClient::new(&s.core.token)?.update(update).await?;
    s.publish(
        "management.events",
        "appium.profiles.updated",
        serde_json::json!({"revision":snapshot.revision}),
    )
    .await;
    Ok(Json(snapshot))
}

async fn verify_appium_profile(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<AppiumVerifyCandidate>,
) -> Result<Json<AppiumVerifyResult>, ApiError> {
    Ok(Json(
        ManagementClient::new(&s.core.token)?.verify(input).await?,
    ))
}

async fn check_appium_profile(
    State(s): State<AdminState>,
    axum::extract::Query(query): axum::extract::Query<AppiumProfileQuery>,
) -> Result<Json<AppiumStatus>, ApiError> {
    Ok(Json(
        ManagementClient::new(&s.core.token)?
            .check(&query.profile_id)
            .await?,
    ))
}
#[derive(serde::Deserialize)]
struct AppiumProfileQuery {
    profile_id: String,
}
