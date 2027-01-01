//! Bounded, explicitly enumerated program inspection and annotation operations.
mod editor;
use super::{PublishedMutation, change, ghidra_reads, valid_id};
use crate::admin::{AdminState, ApiError};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/analysis/projects/{id}/program", get(inspect))
        .route(
            "/admin/api/analysis/projects/{id}/program/label",
            post(label),
        )
        .route("/admin/api/analysis/projects/{id}/program/save", post(save))
        .route("/admin/api/analysis/projects/{id}/program/open", post(open))
        .merge(function_routes())
        .merge(editor::routes())
}

fn function_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/analysis/projects/{id}/program/function/prototype",
            post(set_prototype),
        )
        .route(
            "/admin/api/analysis/projects/{id}/program/function/variable",
            post(set_variable_type),
        )
        .route(
            "/admin/api/analysis/projects/{id}/program/function/variable/rename",
            post(rename_variable),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum View {
    Metadata,
    Regions,
    Functions,
    Imports,
    Exports,
    Bookmarks,
    Globals,
    Pseudocode,
    Signature,
    Variables,
}
#[derive(Deserialize)]
struct Inspect {
    file_id: Option<String>,
    session_generation: Option<String>,
    program: String,
    view: View,
    #[serde(default)]
    offset: u32,
    #[serde(default)]
    function: Option<String>,
}

async fn inspect(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(q): Query<Inspect>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&q.program)?;
    if q.offset > 100_000 {
        return Err(ApiError::validation("invalid offset"));
    }
    let value = if matches!(q.view, View::Variables | View::Signature | View::Pseudocode) {
        inspect_function(&s, &id, &q).await?
    } else {
        inspect_program(&s, &id, &q).await?
    };
    Ok(Json(value))
}

fn program_operation(q: &Inspect) -> Result<&'static str, ApiError> {
    Ok(match q.view {
        View::Metadata => "get_current_program_info",
        View::Regions => "list_segments",
        View::Functions => "list_functions_enhanced",
        View::Imports => "list_imports",
        View::Exports => "list_exports",
        View::Bookmarks => "list_bookmarks",
        View::Globals => "list_globals",
        _ => return Err(ApiError::provider()),
    })
}

async fn inspect_program(s: &AdminState, id: &str, q: &Inspect) -> Result<Value, ApiError> {
    let tool = program_operation(q)?;
    let mut args = json!({"project_id":id,"program":q.program});
    if !matches!(q.view, View::Metadata | View::Bookmarks) {
        args["offset"] = json!(q.offset);
        args["limit"] = json!(100);
    }
    let mut response = ghidra_reads::editor(
        s,
        tool,
        args,
        q.file_id.as_deref(),
        q.session_generation.as_deref(),
    )
    .await?;
    if matches!(q.view, View::Functions) {
        qualify_addresses(&mut response)?;
    }
    Ok(response)
}

// Preserve the address space for every subsequent edit and inspection.
fn qualify_addresses(response: &mut Value) -> Result<(), ApiError> {
    for row in response["functions"]
        .as_array_mut()
        .ok_or_else(ApiError::provider)?
    {
        if let Some(full) = row["address_full"].as_str() {
            row["address"] = json!(full);
        }
    }
    Ok(())
}

async fn inspect_function(s: &AdminState, id: &str, q: &Inspect) -> Result<Value, ApiError> {
    let address = q
        .function
        .as_deref()
        .ok_or_else(|| ApiError::validation("function required"))?;
    valid_id(address)?;
    let mut args = json!({"project_id":id,"program":q.program,"address":address});
    let tool = function_tool(&q.view, &mut args)?;
    ghidra_reads::editor(
        s,
        tool,
        args,
        q.file_id.as_deref(),
        q.session_generation.as_deref(),
    )
    .await
}

fn function_tool(view: &View, args: &mut Value) -> Result<&'static str, ApiError> {
    let tool = match view {
        View::Variables => {
            args["limit"] = json!(200);
            "get_function_variables"
        }
        // get_function_signature is a similarity fingerprint, not a C prototype.
        View::Signature => "get_function_by_address",
        View::Pseudocode => "decompile_function",
        _ => return Err(ApiError::provider()),
    };
    Ok(tool)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Label {
    program: String,
    file_id: String,
    session_generation: String,
    address: String,
    name: String,
}
async fn label(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Label>,
) -> Result<Json<Value>, ApiError> {
    editor::validate(&id, &p.program, &p.address)?;
    check_text(&p.file_id, 512, "Invalid file ID")?;
    if p.name.trim().is_empty() || p.name.len() > 255 || p.name.chars().any(char::is_control) {
        return Err(ApiError::validation("invalid label"));
    }
    editor::edit(
        &s,
        &id,
        "create_label",
        json!({"session_generation":p.session_generation,"file_id":p.file_id,"program":p.program,"address":p.address,"name":p.name}),
        "analysis.program.label_changed",
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    program: String,
    file_id: String,
    session_generation: String,
}
async fn save(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Save>,
) -> Result<Json<Value>, ApiError> {
    editor::program(&id, &p.program)?;
    check_text(&p.file_id, 512, "Invalid file ID")?;
    check_text(&p.session_generation, 512, "Invalid session generation")?;
    let args = json!({"project_id":id,"program":p.program,
        "file_id":p.file_id,"session_generation":p.session_generation});
    let result = ghidra_reads::native_command(&s, "save_program", args).await?;
    let event = save_event(&p, &result)?;
    let location = json!({"project_id":id,"program":p.program,"file_id":p.file_id});
    s.publish("management.events", event, location).await;
    Ok(Json(result))
}

fn save_event(p: &Save, result: &Value) -> Result<&'static str, ApiError> {
    if result["session_generation"] != p.session_generation
        || result["file_id"] != p.file_id
        || result["path"] != p.program
    {
        return Err(ApiError::conflict("Ghidra save target changed"));
    }
    if result["queued"] == true
        && result["delay_seconds"]
            .as_u64()
            .is_some_and(|s| (1..=3600).contains(&s))
    {
        Ok("analysis.program.save_queued")
    } else if result["success"] == true && result["queued"] != true {
        Ok("analysis.program.saved")
    } else {
        Err(ApiError::provider())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    path: String,
    session_generation: String,
}
async fn open(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Open>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.path)?;
    check_text(&p.session_generation, 512, "Invalid session generation")?;
    change(
        &s,
        "ghidra",
        "open_program",
        json!({
            "project_id":id,"path":p.path,"auto_analyze":false,"session_generation":p.session_generation
        }),
        PublishedMutation::new("management.events", "analysis.program.opened"),
    )
    .await
}

fn check_text(value: &str, max: usize, message: &'static str) -> Result<(), ApiError> {
    if value.is_empty()
        || value.len() > max
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(ApiError::validation(message));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prototype {
    program: String,
    file_id: String,
    session_generation: String,
    address: String,
    prototype: String,
    expected_prototype: String,
}
async fn set_prototype(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Prototype>,
) -> Result<Json<Value>, ApiError> {
    editor::validate(&id, &p.program, &p.address)?;
    check_text(&p.file_id, 512, "Invalid file ID")?;
    if !(p.address.starts_with("0x") || p.address.contains(':')) {
        return Err(ApiError::validation("invalid function prototype"));
    }
    check_text(&p.expected_prototype, 4096, "Invalid original prototype")?;
    check_text(&p.prototype, 4096, "invalid function prototype")?;
    editor::edit(
        &s,
        &id,
        "set_function_prototype",
        json!({"program":p.program,"file_id":p.file_id,"session_generation":p.session_generation,"function_address":p.address,"prototype":p.prototype,"expected_prototype":p.expected_prototype}),
        "analysis.program.prototype_changed",
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VariableType {
    program: String,
    file_id: String,
    session_generation: String,
    address: String,
    variable_name: String,
    new_type: String,
    expected_type: String,
}
async fn set_variable_type(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<VariableType>,
) -> Result<Json<Value>, ApiError> {
    editor::validate(&id, &p.program, &p.address)?;
    check_text(&p.file_id, 512, "Invalid file ID")?;
    valid_id(&p.variable_name)?;
    check_text(&p.expected_type, 1024, "Invalid original type")?;
    check_text(&p.new_type, 1024, "invalid variable type")?;
    editor::edit(
        &s,
        &id,
        "set_variable_type",
        json!({"program":p.program,"file_id":p.file_id,"session_generation":p.session_generation,"function_address":p.address,
            "variable_name":p.variable_name,"new_type":p.new_type,"expected_type":p.expected_type}),
        "analysis.program.variable_type_changed",
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameVariable {
    program: String,
    file_id: String,
    session_generation: String,
    address: String,
    old_name: String,
    new_name: String,
}
async fn rename_variable(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<RenameVariable>,
) -> Result<Json<Value>, ApiError> {
    editor::validate(&id, &p.program, &p.address)?;
    check_text(&p.file_id, 512, "Invalid file ID")?;
    valid_id(&p.old_name)?;
    check_text(&p.new_name, 255, "invalid variable name")?;
    editor::edit(
        &s,
        &id,
        "rename_variables",
        json!({"program":p.program,"file_id":p.file_id,"session_generation":p.session_generation,"function_address":p.address,
            "variable_renames":{(p.old_name):p.new_name}}),
        "analysis.program.variable_renamed",
    )
    .await
}
