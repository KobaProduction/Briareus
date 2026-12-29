//! An explicit, path-qualified route for each operation available in the editor.
//! The Hand owns revision checks, trace validation and project autosaving.
use super::super::{analysis_statistics::path_ok, object};
use super::*;
use serde::Serialize;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/analysis/projects/{id}/program/functions",
            get(functions),
        )
        .route(
            "/admin/api/analysis/projects/{id}/program/function",
            get(function),
        )
        .merge(annotation_routes())
}

fn annotation_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/analysis/projects/{id}/program/function/comments",
            get(comments).post(comment),
        )
        .route(
            "/admin/api/analysis/projects/{id}/program/function/annotation",
            get(evidence).post(annotate),
        )
        .route(
            "/admin/api/analysis/projects/{id}/program/function/rename-at",
            post(rename),
        )
}

fn program(id: &str, path: &str) -> Result<(), ApiError> {
    valid_id(id)?;
    if !path_ok(path) {
        return Err(ApiError::validation("Exact program path required"));
    }
    Ok(())
}

fn hex_offset(text: &str) -> bool {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    (1..=16).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_hexdigit())
}

fn address_ok(address: &str) -> bool {
    if let Some((space, offset)) = address.split_once(':') {
        return (1..=128).contains(&space.len())
            && space
                .chars()
                .all(|c| !c.is_control() && !c.is_whitespace() && c != '/')
            && offset.split(':').count() <= 2
            && offset.split(':').all(hex_offset);
    }
    hex_offset(address)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    program: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    offset: u32,
}

async fn functions(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(query): Query<Search>,
) -> Result<Json<Value>, ApiError> {
    program(&id, &query.program)?;
    if query.q.len() > 512
        || query.q.chars().any(char::is_control)
        || query.offset > i32::MAX as u32 - 101
    {
        return Err(ApiError::validation("Invalid function search"));
    }
    let mut args =
        json!({"project_id":id,"program":query.program,"offset":query.offset,"limit":101});
    if !query.q.trim().is_empty() {
        args["filter"] = json!(query.q.trim());
    }
    let data = s
        .hands
        .call("ghidra", "list_functions_enhanced", args)
        .await?;
    page(data, &query.program, query.offset).map(Json)
}

fn page(mut data: Value, path: &str, offset: u32) -> Result<Value, ApiError> {
    if data["program"] != path || !string(&data["file_id"]) {
        return Err(ApiError::provider());
    }
    let file_id = data["file_id"].clone();
    qualify_addresses(&mut data)?;
    let rows = data["functions"]
        .as_array_mut()
        .ok_or_else(ApiError::provider)?;
    let next = (rows.len() > 100).then_some(offset + 100);
    rows.truncate(100);
    for row in rows.iter_mut() {
        if !row["name"].is_string() || !row["address"].as_str().is_some_and(address_ok) {
            return Err(ApiError::provider());
        }
        row["is_thunk"] = json!(row["isThunk"] == true);
        row["is_external"] = json!(row["isExternal"] == true);
    }
    Ok(json!({"file_id":file_id,"functions":rows,"next_offset":next}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    file_id: Option<String>,
    program: String,
    address: String,
}

pub(super) fn validate(id: &str, path: &str, address: &str) -> Result<(), ApiError> {
    program(id, path)?;
    if !address_ok(address) {
        return Err(ApiError::validation("Invalid native address"));
    }
    Ok(())
}

impl Target {
    fn args(&self, id: &str) -> Result<Value, ApiError> {
        validate(id, &self.program, &self.address)?;
        if let Some(id) = &self.file_id {
            check_text(id, 512, "Invalid file ID")?;
        }
        Ok(json!({"project_id":id,"program":self.program,"address":self.address}))
    }

    fn verify(&self, value: &Value) -> Result<(), ApiError> {
        if self
            .file_id
            .as_ref()
            .is_some_and(|id| value["file_id"] != *id)
        {
            return Err(ApiError::conflict("The selected program has changed"));
        }
        if value["program"] != self.program || !string(&value["file_id"]) {
            return Err(ApiError::provider());
        }
        Ok(())
    }
}

fn string(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

async fn function(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(target): Query<Target>,
) -> Result<Json<Value>, ApiError> {
    let mut args = target.args(&id)?;
    args["structured"] = json!(true);
    let mut view = object(s.hands.call("ghidra", "decompile_function", args).await?)?;
    target.verify(&view)?;
    verify_address(&target.address, &view["address"])?;
    if !["name", "signature", "pseudocode"]
        .iter()
        .all(|k| view[*k].is_string())
    {
        return Err(ApiError::provider());
    }
    validate_links(&mut view, "calls")?;
    validate_links(&mut view, "callers")?;
    Ok(Json(view))
}

fn verify_address(expected: &str, actual: &Value) -> Result<(), ApiError> {
    let actual = actual
        .as_str()
        .filter(|s| address_ok(s))
        .ok_or_else(ApiError::provider)?;
    let (space, offset) = actual.split_once(':').ok_or_else(ApiError::provider)?;
    let (wanted_space, wanted_offset) = expected.split_once(':').unwrap_or((space, expected));
    if space != wanted_space
        || !offset
            .split(':')
            .map(normalize)
            .eq(wanted_offset.split(':').map(normalize))
    {
        return Err(ApiError::conflict(
            "The selected function entry has changed",
        ));
    }
    Ok(())
}

fn normalize(offset: &str) -> Option<u64> {
    let hex = offset
        .strip_prefix("0x")
        .or_else(|| offset.strip_prefix("0X"))
        .unwrap_or(offset);
    u64::from_str_radix(hex, 16).ok()
}

fn validate_links(view: &mut Value, key: &str) -> Result<(), ApiError> {
    if !view[format!("{key}_truncated")].is_boolean() {
        return Err(ApiError::provider());
    }
    for link in view[key].as_array_mut().ok_or_else(ApiError::provider)? {
        if key == "callers" && link["kind"].is_null() {
            link["kind"] = json!("internal");
        }
        if !valid_link(link) {
            return Err(ApiError::provider());
        }
    }
    Ok(())
}

fn identified(link: &Value) -> bool {
    let navigable = !link["address"].is_null() || link["reason"] == "program_closed";
    !navigable || (string(&link["file_id"]) && string(&link["program"]))
}

fn valid_link(link: &Value) -> bool {
    let valid_path = link["program"].is_null() || link["program"].as_str().is_some_and(path_ok);
    let valid_address =
        link["address"].is_null() || link["address"].as_str().is_some_and(address_ok);
    valid_path
        && valid_address
        && identified(link)
        && link["name"].is_string()
        && link["site"].is_string()
        && matches!(
            link["kind"].as_str(),
            Some("internal" | "external" | "indirect" | "unresolved")
        )
}

const TYPES: &[&str] = &["plate", "pre", "post", "eol", "repeatable"];

async fn comments(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(target): Query<Target>,
) -> Result<Json<Value>, ApiError> {
    let data = s
        .hands
        .call("ghidra", "get_comment", target.args(&id)?)
        .await?;
    target.verify(&data)?;
    let address = &data["address_full"];
    verify_address(&target.address, &data["address_full"])?;
    let mut result = json!({"program":target.program,"address":address,"file_id":data["file_id"]});
    for key in TYPES {
        let text = data
            .get(*key)
            .filter(|v| v.is_string() || v.is_null())
            .ok_or_else(ApiError::provider)?;
        result[*key] = text.clone();
    }
    Ok(Json(result))
}

async fn evidence(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(target): Query<Target>,
) -> Result<Json<Value>, ApiError> {
    let result = s
        .hands
        .call("ghidra", "read_function_evidence", target.args(&id)?)
        .await?;
    if !["file_id", "revision", "raw_name", "name", "confidence"]
        .iter()
        .all(|k| string(&result[*k]))
        || !result["managed"].is_boolean()
        || !result["verified_runtime_trace"].is_boolean()
    {
        return Err(ApiError::provider());
    }
    Ok(Json(result))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Comment {
    program: String,
    file_id: String,
    address: String,
    r#type: String,
    previous: String,
    comment: String,
}

async fn comment(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Comment>,
) -> Result<Json<Value>, ApiError> {
    validate(&id, &p.program, &p.address)?;
    check_text(&p.file_id, 512, "Invalid file ID")?;
    if !TYPES.contains(&p.r#type.as_str()) || !note_ok(&p.comment) || !note_ok(&p.previous) {
        return Err(ApiError::validation("Invalid comment"));
    }
    edit(
        &s,
        &id,
        "set_comment",
        json!(p),
        "analysis.program.comment_changed",
    )
    .await
}

fn note_ok(text: &str) -> bool {
    text.len() <= 32_768 && !text.contains('\0')
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    kind: String,
    reference: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Annotation {
    program: String,
    file_id: String,
    address: String,
    revision: String,
    expected_native_name: String,
    name: String,
    description: String,
    confidence: String,
    evidence: Evidence,
    replace_existing_comment: bool,
}

async fn annotate(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Annotation>,
) -> Result<Json<Value>, ApiError> {
    validate(&id, &p.program, &p.address)?;
    check_text(&p.file_id, 512, "Invalid file ID")?;
    check_text(&p.revision, 64, "Invalid revision")?;
    edit(
        &s,
        &id,
        "annotate_function",
        json!(p),
        "analysis.program.annotation_changed",
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    program: String,
    address: String,
    file_id: String,
    old_name: String,
    new_name: String,
}

async fn rename(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Rename>,
) -> Result<Json<Value>, ApiError> {
    validate(&id, &p.program, &p.address)?;
    check_text(&p.file_id, 512, "Invalid file ID")?;
    check_text(&p.old_name, 512, "Invalid current name")?;
    check_text(&p.new_name, 255, "Invalid new name")?;
    let args = json!({"program":p.program, "file_id":p.file_id, "old_name":p.address,
        "expected_name":p.old_name, "new_name":p.new_name});
    edit(
        &s,
        &id,
        "rename_function",
        args,
        "analysis.program.function_renamed",
    )
    .await
}

fn check_write(
    tool: &str,
    result: Result<Value, crate::dependencies::ProviderError>,
) -> Result<Value, ApiError> {
    let result = match result {
        Err(crate::dependencies::ProviderError::EditRejected) => {
            return Err(ApiError::conflict(
                "Ghidra rejected the edit. Reload the function and check the current annotation.",
            ));
        }
        other => object(other?)?,
    };
    confirm_edit(tool, result)
}

fn confirm_edit(tool: &str, result: Value) -> Result<Value, ApiError> {
    if result["status"] == "rejected" {
        return Err(ApiError::validation(
            "The new name does not meet the Ghidra naming policy",
        ));
    }
    if tool == "rename_variables" {
        return confirmed_rename(result);
    }
    let confirmed = match tool {
        "annotate_function" => result["readback_verified"] == true,
        _ => result["status"] == "success",
    };
    confirmed.then_some(result).ok_or_else(ApiError::provider)
}

// Both the regular and individual fallback paths return counters. A successful
// transaction alone does not mean Ghidra found the requested variable.
fn confirmed_rename(result: Value) -> Result<Value, ApiError> {
    if result["success"] != true
        || result["variables_renamed"] != 1
        || result["variables_failed"] != 0
        || result
            .get("errors")
            .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
    {
        return Err(ApiError::conflict(
            "Ghidra did not confirm one variable rename. Reload before editing.",
        ));
    }
    Ok(result)
}

// Notify observers of the affected location only. Drafts and evidence are
// returned to the writing client, never copied into the shared event stream.
pub(super) async fn edit(
    s: &AdminState,
    id: &str,
    tool: &str,
    mut args: Value,
    event: &'static str,
) -> Result<Json<Value>, ApiError> {
    args["project_id"] = json!(id);
    let location = json!({"project_id":id,"program":args["program"],"file_id":args["file_id"]});
    let result = s.hands.call("ghidra", tool, args).await;
    let result = check_write(tool, result)?;
    s.publish("management.events", event, location).await;
    Ok(Json(result))
}
