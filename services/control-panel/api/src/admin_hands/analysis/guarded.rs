use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    session_generation: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Delete {
    closed_repository: String,
}

pub(super) async fn release_project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Release>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.session_generation)?;
    change(
        &s,
        "ghidra",
        "release_project_session",
        json!({"project_id":id,"close_project":true,"session_generation":p.session_generation}),
        PublishedMutation::new("management.events", "analysis.project.released"),
    )
    .await
}
pub(super) async fn delete_project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(p): crate::admin::Input<Delete>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&p.closed_repository)?;
    change(
        &s,
        "ghidra",
        "delete_project",
        json!({"project_id":id,"closed_repository":p.closed_repository}),
        PublishedMutation::new("management.events", "analysis.project.deleted"),
    )
    .await
}
