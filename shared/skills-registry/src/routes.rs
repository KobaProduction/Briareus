//! Hand-owned private operator management surface.
//! The Control Panel forwards admitted administrative requests using the service token.
use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

#[derive(Debug)]
pub(crate) struct ApiError(SkillError);
impl From<SkillError> for ApiError {
    fn from(e: SkillError) -> Self {
        Self(e)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self.0 {
            SkillError::InvalidSource
            | SkillError::Manifest
            | SkillError::Metadata
            | SkillError::Range
            | SkillError::Limit
            | SkillError::ExportPath => StatusCode::UNPROCESSABLE_ENTITY,
            SkillError::PrivateExport | SkillError::Denied => StatusCode::FORBIDDEN,
            SkillError::NotFound | SkillError::Disabled => StatusCode::NOT_FOUND,
            SkillError::Conflict | SkillError::Policy => StatusCode::CONFLICT,
            SkillError::Unavailable | SkillError::Storage | SkillError::Integrity => {
                StatusCode::SERVICE_UNAVAILABLE
            }
        };
        (
            status,
            Json(serde_json::json!({"message":self.0.to_string()})),
        )
            .into_response()
    }
}
async fn authorize(State(token): State<Zeroizing<String>>, req: Request, next: Next) -> Response {
    let mut values = req.headers().get_all(header::AUTHORIZATION).iter();
    let allowed = values
        .next()
        .is_some_and(|v| bool::from(v.as_bytes().ct_eq(token.as_bytes())))
        && values.next().is_none();
    let mut result = if allowed {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    };
    result.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    result
}
pub fn router(store: SkillStore, token: &str) -> anyhow::Result<Router> {
    anyhow::ensure!(
        !token.is_empty() && token == token.trim(),
        "private registry token required"
    );
    // Webhook encryption uses the raw service token, not its HTTP Bearer header.
    let webhook_admin = super::webhook_config::admin_routes(store.clone(), token)?;
    let authorization = Zeroizing::new(format!("Bearer {token}"));
    header::HeaderValue::from_str(&authorization)
        .map_err(|_| anyhow::anyhow!("invalid registry token"))?;
    Ok(admin_routes()
        .merge(internal_routes())
        .merge(webhook_admin)
        .layer(middleware::from_fn_with_state(authorization, authorize))
        .with_state(store))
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

fn admin_routes() -> Router<SkillStore> {
    Router::new()
        .route("/private/skills/permissions", get(permissions))
        .route("/private/skills/permissions/{client}", put(set_permissions))
        .route("/private/skills/sources", get(admin_sources).post(create))
        .route(
            "/private/skills/sources/{source}",
            get(info).delete(remove_source),
        )
        .route("/private/skills/sources/{source}/stage", post(stage))
        .route("/private/skills/sources/{source}/sync", post(sync))
        .route("/private/skills/sources/{source}/upstream", get(upstream))
        .route("/private/skills/sources/{source}/export", post(export))
        .route(
            "/private/skills/sources/{source}/draft",
            post(draft).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/private/skills/sources/{source}/activate", post(activate))
        .route("/private/skills/sources/{source}/settings", put(configure))
        .route(
            "/private/skills/sources/{source}/revision",
            delete(remove_revision),
        )
        .route("/private/skills/sources/{source}/review", get(review))
        .route(
            "/private/skills/sources/{source}/review/files",
            get(review_files),
        )
        .route(
            "/private/skills/sources/{source}/review/read",
            get(review_read),
        )
}
fn internal_routes() -> Router<SkillStore> {
    Router::new()
        .route("/private/skills/readers/sources", get(enabled_sources))
        .route(
            "/private/skills/readers/sources/{source}/bootstrap",
            get(bootstrap),
        )
        .route("/private/skills/readers/sources/{source}/files", get(files))
        .route("/private/skills/readers/sources/{source}/read", get(read))
}
async fn permissions(
    State(s): State<SkillStore>,
) -> std::result::Result<Json<DelegationState>, ApiError> {
    Ok(Json(s.delegation_state().await?))
}
async fn set_permissions(
    State(s): State<SkillStore>,
    Path(client): Path<String>,
    headers: axum::http::HeaderMap,
    Json(request): Json<GrantUpdate>,
) -> std::result::Result<Json<DelegationState>, ApiError> {
    let mut values = headers.get_all(SKILLS_OPERATOR_HEADER).iter();
    let actor = values
        .next()
        .and_then(|v| v.to_str().ok())
        .filter(|v| valid_principal_key(v))
        .ok_or(SkillError::Denied)?;
    if values.next().is_some() {
        return Err(SkillError::Denied.into());
    }
    Ok(Json(s.update_grants(actor, &client, request).await?))
}
async fn admin_sources(
    State(s): State<SkillStore>,
) -> std::result::Result<Json<Vec<SourceInfo>>, ApiError> {
    Ok(Json(s.sources().await?))
}
async fn create(
    State(s): State<SkillStore>,
    Json(spec): Json<SourceSpec>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.create(spec).await?))
}
async fn info(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.info(&source).await?))
}
async fn upstream(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<Generation>,
) -> std::result::Result<Json<UpstreamCommit>, ApiError> {
    Ok(Json(s.upstream_commit(&source, q.generation).await?))
}
async fn export(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Json(q): Json<ExportRequest>,
) -> std::result::Result<Response, ApiError> {
    let bytes = s.export(&source, q).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip"),
            (header::CONTENT_DISPOSITION, "attachment"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}
async fn stage(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Json(q): Json<Stage>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.stage_github(&source, q.generation, q.commit).await?))
}
async fn sync(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    headers: axum::http::HeaderMap,
    Json(q): Json<Generation>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    // The operator principal comes only from the verified Gateway browser
    // session through the Control Panel API and trusted service-token proxy.
    let mut values = headers.get_all(SKILLS_OPERATOR_HEADER).iter();
    let operator = values
        .next()
        .and_then(|v| v.to_str().ok())
        .filter(|v| valid_principal_key(v))
        .ok_or(SkillError::Denied)?;
    if values.next().is_some() {
        return Err(SkillError::Denied.into());
    }
    Ok(Json(
        s.sync_github(&source, q.generation, None, Some(operator.to_owned()))
            .await?,
    ))
}
async fn draft(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Json(q): Json<Draft>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(
        s.stage_edit(&source, q.generation, q.parent, q.edit)
            .await?,
    ))
}
async fn activate(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Json(q): Json<Activation>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.activate(&source, q.generation, q.revision).await?))
}
async fn configure(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Json(q): Json<Configuration>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.configure(&source, q.generation, q.settings).await?))
}
async fn remove_source(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<Generation>,
) -> std::result::Result<Json<Removed>, ApiError> {
    s.remove_source(&source, q.generation).await?;
    Ok(Json(Removed { removed: true }))
}
async fn remove_revision(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<Activation>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(
        s.remove_revision(&source, q.generation, q.revision).await?,
    ))
}
async fn review(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<RevisionQuery>,
) -> std::result::Result<Json<Vec<SkillSummary>>, ApiError> {
    Ok(Json(s.review(&source, &q.revision).await?))
}
async fn review_files(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<SkillQuery>,
) -> std::result::Result<Json<Vec<FileInfo>>, ApiError> {
    Ok(Json(s.review_files(&source, &q.revision, &q.key()).await?))
}
async fn review_read(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<ReadQuery>,
) -> std::result::Result<Json<ReadChunk>, ApiError> {
    Ok(Json(
        s.review_read(&source, &q.revision, &q.key(), &q.path, q.offset, q.limit)
            .await?,
    ))
}
async fn enabled_sources(
    State(s): State<SkillStore>,
) -> std::result::Result<Json<Vec<EnabledSource>>, ApiError> {
    let sources = s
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
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<ScopeQuery>,
) -> std::result::Result<Json<Bootstrap>, ApiError> {
    Ok(Json(s.bootstrap(&source, q.service.as_deref()).await?))
}
async fn files(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<SkillQuery>,
) -> std::result::Result<Json<Vec<FileInfo>>, ApiError> {
    Ok(Json(s.list_files(&source, &q.revision, &q.key()).await?))
}
async fn read(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Query(q): Query<ReadQuery>,
) -> std::result::Result<Json<ReadChunk>, ApiError> {
    Ok(Json(
        s.read(&source, &q.revision, &q.key(), &q.path, q.offset, q.limit)
            .await?,
    ))
}
