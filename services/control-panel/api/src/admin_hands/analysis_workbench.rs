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

async fn inspect_program(s: &AdminState, id: &str, q: &Inspect) -> Result<Value, ApiError> {
    let (tool, operation) = match q.view {
        View::Metadata => ("program_read", "get_current_program_info"),
        View::Regions => ("program_read", "list_data_regions"),
        View::Functions => ("query_functions", "list"),
        View::Imports => ("program_read", "list_imports"),
        View::Exports => ("program_read", "list_exports"),
        View::Bookmarks => ("annotation_bookmark_read", "list_bookmarks"),
        View::Globals => ("program_memory_read", "list_globals"),
        _ => return Err(ApiError::provider()),
    };
    let mut args = json!({"operation":operation,"project_id":id,"program":q.program,"offset":q.offset,"limit":100});
    let selected_tool = if matches!(q.view, View::Functions) {
        query_family(s, &mut args).await?
    } else {
        tool
    };
    Ok(s.hands.call("analysis-g", selected_tool, args).await?)
}

async fn query_family(s: &AdminState, args: &mut Value) -> Result<&'static str, ApiError> {
    let mode = vocabulary(s).await?;
    args.as_object_mut().unwrap().remove("operation");
    args["kind"] = json!("list");
    Ok(if mode == "command" {
        "query_actions"
    } else {
        "query_functions"
    })
}

async fn vocabulary(s: &AdminState) -> Result<String, ApiError> {
    let mode = s
        .hands
        .call("analysis-g", "diagnostics", json!({"topic":"mode"}))
        .await?;
    match mode["mode"].as_str() {
        Some("command") => Ok("command".into()),
        Some("standard") => Ok("standard".into()),
        _ => Err(ApiError::provider()),
    }
}

async fn inspect_function(s: &AdminState, id: &str, q: &Inspect) -> Result<Value, ApiError> {
    let address = q
        .function
        .as_deref()
        .ok_or_else(|| ApiError::validation("function required"))?;
    valid_id(address)?;
    let command = vocabulary(s).await? == "command";
    match q.view {
        View::Variables => inspect_variables(s, id, &q.program, address, command).await,
        View::Signature => inspect_signature(s, id, &q.program, address, command).await,
        View::Pseudocode => inspect_pseudocode(s, id, &q.program, address, command).await,
        _ => Err(ApiError::provider()),
    }
}

async fn inspect_variables(
    s: &AdminState,
    id: &str,
    program: &str,
    address: &str,
    command: bool,
) -> Result<Value, ApiError> {
    let (tool, operation) = if command {
        ("action_read", "get_action_variables")
    } else {
        ("function_read", "get_function_variables")
    };
    Ok(s.hands.call("analysis-g", tool, json!({
        "operation":operation,"project_id":id,"program":program,"address":address,"limit":200
    })).await?)
}

async fn inspect_signature(
    s: &AdminState,
    id: &str,
    program: &str,
    address: &str,
    command: bool,
) -> Result<Value, ApiError> {
    let (tool, operation) = if command {
        ("action_read", "get_action_signature")
    } else {
        ("function_read", "get_function_signature")
    };
    Ok(s.hands
        .call(
            "analysis-g",
            tool,
            json!({
                "operation":operation,"project_id":id,"program":program,"address":address
            }),
        )
        .await?)
}

async fn inspect_pseudocode(
    s: &AdminState,
    id: &str,
    program: &str,
    address: &str,
    command: bool,
) -> Result<Value, ApiError> {
    let (tool, operation, selector) = if command {
        ("action_behavior", "get_high_level_behavior_view", "action")
    } else {
        ("function_behavior", "decompile_function", "address")
    };
    let mut args = json!({"operation":operation,"project_id":id,"program":program});
    args[selector] = json!(address);
    Ok(s.hands.call("analysis-g", tool, args).await?)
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
        "analysis-g",
        "annotation_bookmark_write",
        json!({
            "operation":"create_label","project_id":id,"program":p.program,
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
        "analysis-g",
        "program_save",
        json!({
            "operation":"save_program","project_id":id,"program":p.program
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
        "analysis-g",
        "program_session",
        json!({
            "operation":"open_project_program","project_id":id,"path":p.path,"auto_analyze":false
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
    let (tool, operation) = rename_family(&s).await?;
    mutate_function(
        &s,
        &id,
        tool,
        json!({
            "operation":operation,"program":p.program,"old_name":p.old_name,"new_name":p.new_name
        }),
        "analysis.program.function_renamed",
    )
    .await
}

async fn rename_family(s: &AdminState) -> Result<(&'static str, &'static str), ApiError> {
    Ok(if vocabulary(s).await? == "command" {
        ("action_edit", "set_action_name")
    } else {
        ("function_edit", "rename_function")
    })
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
        "analysis-g",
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
    let (tool, operation) = prototype_family(&s).await?;
    let args = json!({"operation":operation,"program":p.program,"prototype":p.prototype});
    mutate_at(
        &s,
        &id,
        tool,
        args,
        (&p.address, "analysis.program.prototype_changed"),
    )
    .await
}

async fn prototype_family(s: &AdminState) -> Result<(&'static str, &'static str), ApiError> {
    Ok(if vocabulary(s).await? == "command" {
        ("action_edit", "set_action_prototype")
    } else {
        ("function_edit", "set_function_prototype")
    })
}

async fn edit_family(s: &AdminState) -> Result<&'static str, ApiError> {
    Ok(if vocabulary(s).await? == "command" {
        "action_edit"
    } else {
        "function_edit"
    })
}

async fn mutate_at(
    s: &AdminState,
    id: &str,
    tool: &str,
    mut args: Value,
    metadata: (&str, &'static str),
) -> Result<Json<Value>, ApiError> {
    let command = tool == "action_edit";
    args[if command {
        "action_address"
    } else {
        "function_address"
    }] = json!(metadata.0);
    mutate_function(s, id, tool, args, metadata.1).await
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
    let tool = edit_family(&s).await?;
    let args = json!({"operation":"set_variable_type","program":p.program,
        "variable_name":p.variable_name,"new_type":p.new_type});
    mutate_at(
        &s,
        &id,
        tool,
        args,
        (&p.address, "analysis.program.variable_type_changed"),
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
    let tool = edit_family(&s).await?;
    let mut renames = serde_json::Map::new();
    renames.insert(p.old_name, json!(p.new_name));
    let args =
        json!({"operation":"rename_variables","program":p.program,"variable_renames":renames});
    mutate_at(
        &s,
        &id,
        tool,
        args,
        (&p.address, "analysis.program.variable_renamed"),
    )
    .await
}
