//! Bounded, explicitly enumerated program inspection and annotation operations.
use super::{PublishedMutation, change, valid_id};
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
}

fn function_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/analysis/projects/{id}/program/function/rename",
            post(rename_function),
        )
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
    let mut response = s.hands.call("ghidra", tool, args).await?;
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
    let tool = match q.view {
        View::Variables => {
            args["limit"] = json!(200);
            "get_function_variables"
        }
        // get_function_signature is a similarity fingerprint, not a C prototype.
        View::Signature => "get_function_by_address",
        View::Pseudocode => "decompile_function",
        _ => return Err(ApiError::provider()),
    };
    Ok(s.hands.call("ghidra", tool, args).await?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Label {
    program: String,
    address: String,
    name: String,
}
async fn label(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Label>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.program)?;
    valid_id(&p.address)?;
    if p.name.trim().is_empty() || p.name.len() > 255 || p.name.chars().any(char::is_control) {
        return Err(ApiError::validation("invalid label"));
    }
    change(
        &s,
        "ghidra",
        "create_label",
        json!({
            "project_id":id,"program":p.program,
            "address":p.address,"name":p.name
        }),
        PublishedMutation::new("management.events", "analysis.program.label_changed"),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    program: String,
}
async fn save(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Save>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.program)?;
    change(
        &s,
        "ghidra",
        "save_program",
        json!({
            "project_id":id,"program":p.program
        }),
        PublishedMutation::new("management.events", "analysis.program.saved"),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    path: String,
}
async fn open(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Open>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.path)?;
    change(
        &s,
        "ghidra",
        "open_program",
        json!({
            "project_id":id,"path":p.path,"auto_analyze":false
        }),
        PublishedMutation::new("management.events", "analysis.program.opened"),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameFunction {
    program: String,
    old_name: String,
    new_name: String,
}
async fn rename_function(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<RenameFunction>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.program)?;
    valid_id(&p.old_name)?;
    check_text(&p.new_name, 255, "invalid function name")?;
    mutate_function(
        &s,
        &id,
        "rename_function",
        json!({"program":p.program,"old_name":p.old_name,"new_name":p.new_name
        }),
        "analysis.program.function_renamed",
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

async fn mutate_function(
    s: &AdminState,
    id: &str,
    tool: &str,
    mut args: Value,
    event: &'static str,
) -> Result<Json<Value>, ApiError> {
    args["project_id"] = json!(id);
    change(
        s,
        "ghidra",
        tool,
        args,
        PublishedMutation::new("management.events", event),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prototype {
    program: String,
    address: String,
    prototype: String,
}
async fn set_prototype(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Prototype>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.program)?;
    valid_id(&p.address)?;
    if !(p.address.starts_with("0x") || p.address.contains(':')) {
        return Err(ApiError::validation("invalid function prototype"));
    }
    check_text(&p.prototype, 4096, "invalid function prototype")?;
    mutate_function(
        &s,
        &id,
        "set_function_prototype",
        json!({"program":p.program,"function_address":p.address,"prototype":p.prototype}),
        "analysis.program.prototype_changed",
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VariableType {
    program: String,
    address: String,
    variable_name: String,
    new_type: String,
}
async fn set_variable_type(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<VariableType>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.program)?;
    valid_id(&p.address)?;
    valid_id(&p.variable_name)?;
    check_text(&p.new_type, 1024, "invalid variable type")?;
    mutate_function(
        &s,
        &id,
        "set_variable_type",
        json!({"program":p.program,"function_address":p.address,
            "variable_name":p.variable_name,"new_type":p.new_type}),
        "analysis.program.variable_type_changed",
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameVariable {
    program: String,
    address: String,
    old_name: String,
    new_name: String,
}
async fn rename_variable(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<RenameVariable>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.program)?;
    valid_id(&p.address)?;
    valid_id(&p.old_name)?;
    check_text(&p.new_name, 255, "invalid variable name")?;
    mutate_function(
        &s,
        &id,
        "rename_variables",
        json!({"program":p.program,"function_address":p.address,
            "variable_renames":{(p.old_name):p.new_name}}),
        "analysis.program.variable_renamed",
    )
    .await
}
