//! Validate the native program identity before projecting editor reads.
use super::*;

pub(super) fn page(mut data: Value, path: &str, offset: u32) -> Result<Value, ApiError> {
    if data["program"] != path || !string(&data["file_id"]) || !string(&data["session_generation"])
    {
        return Err(ApiError::provider());
    }
    qualify_addresses(&mut data)?;
    let rows = data["functions"]
        .as_array_mut()
        .ok_or_else(ApiError::provider)?;
    let next = (rows.len() > 100).then_some(offset + 100);
    rows.truncate(100);
    for row in rows {
        qualify_row(row)?;
    }
    Ok(
        json!({"file_id":data["file_id"],"session_generation":data["session_generation"],
        "functions":data["functions"],"next_offset":next}),
    )
}

fn qualify_row(row: &mut Value) -> Result<(), ApiError> {
    if !row["name"].is_string() || !row["address"].as_str().is_some_and(address_ok) {
        return Err(ApiError::provider());
    }
    row["is_thunk"] = json!(row["isThunk"] == true);
    row["is_external"] = json!(row["isExternal"] == true);
    Ok(())
}

pub(super) fn metadata(target: &Target, data: Value) -> Result<Json<Value>, ApiError> {
    target.verify(&data)?;
    verify_address(&target.address, &data["address_full"])?;
    if !["name", "prototype", "session_generation"]
        .iter()
        .all(|k| string(&data[*k]))
    {
        return Err(ApiError::provider());
    }
    Ok(Json(
        json!({"file_id":data["file_id"],"program":target.program,
        "session_generation":data["session_generation"],"address":data["address_full"],
        "name":data["name"],"signature":data["prototype"]}),
    ))
}

pub(super) fn decompiled(target: &Target, mut view: Value) -> Result<Json<Value>, ApiError> {
    target.verify(&view)?;
    verify_address(&target.address, &view["address"])?;
    if !string(&view["session_generation"])
        || !["name", "signature", "pseudocode"]
            .iter()
            .all(|k| view[*k].is_string())
    {
        return Err(ApiError::provider());
    }
    validate_links(&mut view, "calls")?;
    validate_links(&mut view, "callers")?;
    Ok(Json(view))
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
