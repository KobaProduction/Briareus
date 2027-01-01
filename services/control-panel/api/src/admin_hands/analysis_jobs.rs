//! Launch a native project sweep through the same admission path as MCP.
use super::{object, valid_id, valid_program_path};
use crate::admin::{AdminState, ApiError, Input};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AnalysisRequest {
    job_id: String,
    folder: String,
    session_generation: String,
}

impl AnalysisRequest {
    fn validate(&self) -> Result<(), ApiError> {
        if self.folder != "/" && !valid_program_path(&self.folder) {
            return Err(ApiError::validation("Invalid project folder"));
        }
        let id =
            Uuid::parse_str(&self.job_id).map_err(|_| ApiError::validation("Invalid job ID"))?;
        if id.to_string() != self.job_id || id.get_version_num() != 4 {
            return Err(ApiError::validation("Expected a random job UUID"));
        }
        valid_id(&self.session_generation)
    }

    fn receipt(&self, project: &str, data: Value) -> Result<Json<Value>, ApiError> {
        if data["project_id"] != project
            || data["job_id"] != self.job_id
            || data["operation"] != "project_analysis"
            || data["project_spec"]["folder"] != self.folder
            || !data["state"].is_string()
        {
            return Err(ApiError::provider());
        }
        Ok(Json(json!({"job_id":self.job_id,"state":data["state"]})))
    }
}

fn ensure_analysis_session(project: &Value, generation: &str) -> Result<(), ApiError> {
    let session = &project["session"];
    if session["session"] != "active"
        || session["session_generation"] != generation
        || session["running"] == true
        || project["programs_refreshing"] == true
        || project["warnings"]
            .as_array()
            .is_none_or(|rows| rows.iter().any(|row| row == "programs_unavailable"))
    {
        return Err(ApiError::conflict("Project session changed or busy"));
    }
    Ok(())
}

async fn check_session(s: &AdminState, id: &str, generation: &str) -> Result<(), ApiError> {
    // Hand admission remains authoritative. Never launch from missing context.
    let project = super::ghidra_reads::project(s, id, "/").await?;
    ensure_analysis_session(&project, generation)?;
    if !project["programs"].as_array().is_some_and(Vec::is_empty) {
        return Err(ApiError::conflict(
            "Close open programs before project analysis",
        ));
    }
    Ok(())
}

pub(super) async fn start(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Input(req): Input<AnalysisRequest>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    req.validate()?;
    check_session(&s, &id, &req.session_generation).await?;
    let args = json!({"project_id":id,"folder":req.folder,"job_id":req.job_id,"session_generation":req.session_generation});
    let result = super::ghidra_reads::command(&s, "start_project_analysis_job", args).await?;
    let receipt = req.receipt(&id, object(result)?)?;
    s.publish(
        "management.events",
        "analysis.jobs.changed",
        json!({"job_id":req.job_id,"project_id":id}),
    )
    .await;
    Ok(receipt)
}
