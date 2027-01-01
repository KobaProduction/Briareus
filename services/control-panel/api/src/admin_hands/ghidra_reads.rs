//! Authenticated Ghidra reads. Only fixed Hand endpoints enter this adapter.
//! The caller can select a resource, never an arbitrary operation or URL.
use super::{object, valid_id, valid_program_path};
use crate::{
    admin::{AdminState, ApiError},
    private_http::PrivateHttp,
};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

const READ: Duration = Duration::from_secs(5);
const EDITOR: Duration = Duration::from_secs(180);
const MIB: usize = 1024 * 1024;

fn client(s: &AdminState) -> Result<PrivateHttp, ApiError> {
    PrivateHttp::new(s.hands.ghidra_token(&s.core.token), EDITOR)
        .map_err(|_| ApiError::unavailable())
}

fn rejection(status: StatusCode) -> ApiError {
    match status.as_u16() {
        400 | 422 => ApiError::validation("Invalid Ghidra selection"),
        404 => ApiError::not_found("Ghidra resource not found"),
        409 => ApiError::conflict("Ghidra resource is busy or has changed"),
        429 | 503 | 504 => ApiError::unavailable(),
        _ => ApiError::provider(),
    }
}

async fn read(
    s: &AdminState,
    path: &'static str,
    body: Option<Value>,
    timeout: Duration,
    max: usize,
) -> Result<Value, ApiError> {
    let http = client(s)?;
    let url = s
        .hands
        .ghidra_admin
        .join(path)
        .map_err(|_| ApiError::unavailable())?;
    let request = match body {
        Some(args) => http.request(Method::POST, url).json(&args),
        None => http.request(Method::GET, url),
    };
    http.json(request.timeout(timeout), max, rejection).await
}

const NATIVE_ACTIONS: &[&str] = &[
    "open_program",
    "save_program",
    "create_label",
    "set_comment",
    "rename_function",
    "set_function_prototype",
    "set_variable_type",
    "rename_variables",
    "annotate_function",
];
const ADMIN_ACTIONS: &[(&str, &str)] = &[
    ("create_project", "create-project"),
    ("open_project", "open-project"),
    ("close_project", "close-project"),
    ("delete_project", "delete-project"),
    ("rename_project", "rename-project"),
    ("release_project_session", "release-session"),
    ("set_worker_enabled", "set-worker-enabled"),
    ("clear_worker_queue", "clear-worker-queue"),
    ("hard_stop_worker", "hard-stop-worker"),
    ("start_worker", "start-worker"),
    ("recover_worker", "recover-worker"),
    ("set_worker_max_heap_mb", "set-worker-heap"),
    ("set_job_capacity", "set-job-capacity"),
    ("job_cancel", "cancel-job"),
    ("start_project_analysis_job", "start-project-analysis"),
    ("project_session_settings", "session-settings"),
    ("set_project_idle_timeout", "set-idle-timeout"),
];

async fn post_command(s: &AdminState, route: &str, args: Value) -> Result<Value, ApiError> {
    let url = s
        .hands
        .ghidra_admin
        .join(route)
        .map_err(|_| ApiError::unavailable())?;
    let http = client(s)?;
    let request = http.request(Method::POST, url).json(&args).timeout(EDITOR);
    object(http.json(request, MIB, rejection).await?)
}

pub(super) async fn native_command(
    s: &AdminState,
    action: &str,
    args: Value,
) -> Result<Value, ApiError> {
    if !NATIVE_ACTIONS.contains(&action) {
        return Err(ApiError::validation("Unsupported Ghidra editor action"));
    }
    post_command(s, &format!("native-commands/{action}"), args).await
}

pub(super) async fn command(s: &AdminState, action: &str, args: Value) -> Result<Value, ApiError> {
    let mapped = ADMIN_ACTIONS
        .iter()
        .find(|(name, _)| *name == action)
        .map(|(_, mapped)| *mapped)
        .ok_or_else(|| ApiError::validation("Unsupported Ghidra administration action"))?;
    post_command(s, &format!("commands/{mapped}"), args).await
}

pub(crate) async fn overview(s: &AdminState, refresh: bool) -> Result<Value, ApiError> {
    let http = client(s)?;
    let mut url = s
        .hands
        .ghidra_admin
        .join("projects")
        .map_err(|_| ApiError::unavailable())?;
    if refresh {
        url.query_pairs_mut().append_pair("refresh", "true");
    }
    let request = http.request(Method::GET, url).timeout(READ);
    let data: Value = http.json(request, 16 * MIB, rejection).await?;
    if !crate::wire::valid("AnalysisOverview", &data) {
        return Err(ApiError::provider());
    }
    crate::snapshots::decorate_overview(data).map_err(|_| ApiError::provider())
}

fn validate_session(session: &Value, id: &str) -> Result<(), ApiError> {
    if session["project_id"] != id || !crate::wire::valid("AnalysisSession", session) {
        return Err(ApiError::provider());
    }
    Ok(())
}

pub(super) async fn session(s: &AdminState, id: &str) -> Result<Value, ApiError> {
    let args = json!({"project_id":id});
    let data = read(s, "project-session", Some(args), READ, MIB).await?;
    validate_session(&data, id)?;
    Ok(data)
}

pub(super) async fn project(s: &AdminState, id: &str, folder: &str) -> Result<Value, ApiError> {
    if folder != "/" && !valid_program_path(folder) {
        return Err(ApiError::validation("Invalid project folder"));
    }
    let args = json!({"project_id":id,"folder":folder});
    let data = read(s, "project", Some(args), READ, 16 * MIB).await?;
    validate_session(&data["session"], id)?;
    if data["folder"] != folder
        || !data["files"].is_object()
        || !data["programs"].is_array()
        || !data["warnings"].is_array()
    {
        return Err(ApiError::provider());
    }
    Ok(data)
}

pub(super) async fn statistics(s: &AdminState, args: Value) -> Result<Value, ApiError> {
    object(read(s, "project-statistics", Some(args), READ, 16 * MIB).await?)
}

pub(super) async fn jobs(s: &AdminState, args: Value) -> Result<Value, ApiError> {
    object(read(s, "project-jobs", Some(args), READ, 16 * MIB).await?)
}

pub(super) async fn capacity(s: &AdminState) -> Result<Value, ApiError> {
    object(read(s, "job-capacity", None, READ, MIB).await?)
}

pub(super) async fn heap(s: &AdminState, index: u32) -> Result<Value, ApiError> {
    let http = client(s)?;
    let mut url = s
        .hands
        .ghidra_admin
        .join("worker-heap")
        .map_err(|_| ApiError::unavailable())?;
    url.query_pairs_mut()
        .append_pair("worker_index", &index.to_string());
    let req = http.request(Method::GET, url).timeout(READ);
    let response: Value = http.json(req, MIB, rejection).await?;
    if response["worker_index"] != index {
        return Err(ApiError::provider());
    }
    Ok(response)
}

pub(super) async fn editor(
    s: &AdminState,
    operation: &'static str,
    arguments: Value,
    file: Option<&str>,
    generation: Option<&str>,
) -> Result<Value, ApiError> {
    let mut body = json!({"operation":operation,"arguments":arguments});
    for (name, value) in [("file_id", file), ("session_generation", generation)] {
        if let Some(v) = value {
            valid_id(v)?;
            body[name] = json!(v);
        }
    }
    let result = read(s, "editor/read", Some(body), EDITOR, 32 * MIB).await?;
    for (name, expected) in [("file_id", file), ("session_generation", generation)] {
        if let Some(expected) = expected
            && result.get(name).is_some_and(|v| v != expected)
        {
            return Err(ApiError::conflict("Ghidra program identity changed"));
        }
    }
    Ok(result)
}
