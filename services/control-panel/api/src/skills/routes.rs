//! Administration is admitted by the existing Gateway-backed admin middleware;
//! the Hand receives only enabled reads through the existing service-token layer.
use super::*;
use crate::{
    admin::{AdminState, ApiError, Input},
    internal::InternalState,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};

impl From<SkillError> for ApiError {
    fn from(e: SkillError) -> Self {
        match e {
            SkillError::InvalidSource
            | SkillError::Manifest
            | SkillError::Metadata
            | SkillError::Range
            | SkillError::Limit => Self::validation(&e.to_string()),
            SkillError::NotFound | SkillError::Disabled => Self::not_found(&e.to_string()),
            SkillError::Conflict | SkillError::Policy => Self::conflict(&e.to_string()),
            SkillError::Unavailable | SkillError::Storage | SkillError::Integrity => {
                Self::unavailable()
            }
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    generation: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    generation: u64,
    commit: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    generation: u64,
    parent: Option<String>,
    edit: DraftEdit,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activation {
    generation: u64,
    revision: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    generation: u64,
    settings: Settings,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionQuery {
    revision: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeQuery {
    service: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillQuery {
    revision: String,
    package: String,
    name: String,
}
impl SkillQuery {
    fn key(&self) -> SkillKey {
        SkillKey {
            package: self.package.clone(),
            name: self.name.clone(),
        }
    }
}
fn default_limit() -> usize {
    8192
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadQuery {
    revision: String,
    package: String,
    name: String,
    path: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}
impl ReadQuery {
    fn key(&self) -> SkillKey {
        SkillKey {
            package: self.package.clone(),
            name: self.name.clone(),
        }
    }
}
#[derive(Serialize)]
struct Removed {
    removed: bool,
}

pub(crate) fn admin_routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/skills/sources", get(admin_sources).post(create))
        .route(
            "/admin/api/skills/sources/{source}",
            get(info).delete(remove_source),
        )
        .route("/admin/api/skills/sources/{source}/stage", post(stage))
        .route(
            "/admin/api/skills/sources/{source}/draft",
            post(draft).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/admin/api/skills/sources/{source}/activate",
            post(activate),
        )
        .route(
            "/admin/api/skills/sources/{source}/settings",
            put(configure),
        )
        .route(
            "/admin/api/skills/sources/{source}/revision",
            delete(remove_revision),
        )
        .route("/admin/api/skills/sources/{source}/review", get(review))
        .route(
            "/admin/api/skills/sources/{source}/review/files",
            get(review_files),
        )
        .route(
            "/admin/api/skills/sources/{source}/review/read",
            get(review_read),
        )
}
pub(crate) fn internal_routes() -> Router<InternalState> {
    Router::new()
        .route("/internal/skills/sources", get(enabled_sources))
        .route(
            "/internal/skills/sources/{source}/bootstrap",
            get(bootstrap),
        )
        .route("/internal/skills/sources/{source}/files", get(files))
        .route("/internal/skills/sources/{source}/read", get(read))
}
async fn admin_sources(
    State(s): State<AdminState>,
) -> std::result::Result<Json<Vec<SourceInfo>>, ApiError> {
    Ok(Json(s.core.skills.sources().await?))
}
async fn create(
    State(s): State<AdminState>,
    Input(spec): Input<SourceSpec>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.core.skills.create(spec).await?))
}
async fn info(
    State(s): State<AdminState>,
    Path(source): Path<String>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.core.skills.info(&source).await?))
}
async fn stage(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Input(q): Input<Stage>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(
        s.core
            .skills
            .stage_github(&source, q.generation, q.commit)
            .await?,
    ))
}
async fn draft(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Input(q): Input<Draft>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(
        s.core
            .skills
            .stage_edit(&source, q.generation, q.parent, q.edit)
            .await?,
    ))
}
async fn activate(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Input(q): Input<Activation>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(
        s.core
            .skills
            .activate(&source, q.generation, q.revision)
            .await?,
    ))
}
async fn configure(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Input(q): Input<Configuration>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(
        s.core
            .skills
            .configure(&source, q.generation, q.settings)
            .await?,
    ))
}
async fn remove_source(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Query(q): Query<Generation>,
) -> std::result::Result<Json<Removed>, ApiError> {
    s.core.skills.remove_source(&source, q.generation).await?;
    Ok(Json(Removed { removed: true }))
}
async fn remove_revision(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Query(q): Query<Activation>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(
        s.core
            .skills
            .remove_revision(&source, q.generation, q.revision)
            .await?,
    ))
}
async fn review(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Query(q): Query<RevisionQuery>,
) -> std::result::Result<Json<Vec<SkillSummary>>, ApiError> {
    Ok(Json(s.core.skills.review(&source, &q.revision).await?))
}
async fn review_files(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Query(q): Query<SkillQuery>,
) -> std::result::Result<Json<Vec<FileInfo>>, ApiError> {
    Ok(Json(
        s.core
            .skills
            .review_files(&source, &q.revision, &q.key())
            .await?,
    ))
}
async fn review_read(
    State(s): State<AdminState>,
    Path(source): Path<String>,
    Query(q): Query<ReadQuery>,
) -> std::result::Result<Json<ReadChunk>, ApiError> {
    Ok(Json(
        s.core
            .skills
            .review_read(&source, &q.revision, &q.key(), &q.path, q.offset, q.limit)
            .await?,
    ))
}
async fn enabled_sources(
    State(s): State<InternalState>,
) -> std::result::Result<Json<Vec<EnabledSource>>, ApiError> {
    let sources = s
        .skills
        .sources()
        .await?
        .into_iter()
        .filter_map(|s| {
            if !s.settings.enabled {
                return None;
            }
            s.active.map(|revision| EnabledSource {
                source: s.source.id,
                revision,
                generation: s.generation,
            })
        })
        .collect();
    Ok(Json(sources))
}
async fn bootstrap(
    State(s): State<InternalState>,
    Path(source): Path<String>,
    Query(q): Query<ScopeQuery>,
) -> std::result::Result<Json<Bootstrap>, ApiError> {
    Ok(Json(
        s.skills.bootstrap(&source, q.service.as_deref()).await?,
    ))
}
async fn files(
    State(s): State<InternalState>,
    Path(source): Path<String>,
    Query(q): Query<SkillQuery>,
) -> std::result::Result<Json<Vec<FileInfo>>, ApiError> {
    Ok(Json(
        s.skills.list_files(&source, &q.revision, &q.key()).await?,
    ))
}
async fn read(
    State(s): State<InternalState>,
    Path(source): Path<String>,
    Query(q): Query<ReadQuery>,
) -> std::result::Result<Json<ReadChunk>, ApiError> {
    Ok(Json(
        s.skills
            .read(&source, &q.revision, &q.key(), &q.path, q.offset, q.limit)
            .await?,
    ))
}
