//! Hand-owned private operator management surface.
//! The Control Panel forwards admitted administrative requests using the service token.
use super::*;
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Deserialize;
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
        .merge(super::polling::admin_routes())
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
fn admin_routes() -> Router<SkillStore> {
    Router::new()
        .route("/private/skills/sources", get(admin_sources).post(create))
        .route("/private/skills/sources/{source}", get(info))
        .route(
            "/private/skills/sources/{source}/import",
            post(import_github),
        )
        .route("/private/skills/sources/{source}/sync", post(sync))
        .route(
            "/private/skills/sources/{source}/visibility",
            put(visibility),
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
async fn admin_sources(
    State(s): State<SkillStore>,
) -> std::result::Result<Json<Vec<SourceInfo>>, ApiError> {
    Ok(Json(s.sources().await?))
}
async fn create(
    State(s): State<SkillStore>,
    Json(spec): Json<SourceSpec>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    if spec.kind != SourceKind::Github {
        return Err(SkillError::InvalidSource.into());
    }
    Ok(Json(s.create(spec).await?))
}
async fn info(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.info(&source).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisibilityUpdate {
    generation: u64,
    enabled: bool,
    target: VisibilityTarget,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum VisibilityTarget {
    Source,
    Package { package: String },
    Skill { package: String, name: String },
}

async fn import_github(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Json(q): Json<Generation>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    Ok(Json(s.import_github(&source, q.generation).await?))
}

async fn visibility(
    State(s): State<SkillStore>,
    Path(source): Path<String>,
    Json(q): Json<VisibilityUpdate>,
) -> std::result::Result<Json<SourceInfo>, ApiError> {
    let current = s.info(&source).await?;
    if current.generation != q.generation {
        return Err(SkillError::Conflict.into());
    }
    let mut settings = current.settings;
    let active = current.active.ok_or(SkillError::Disabled)?;
    let skills = s.review(&source, &active).await?;
    match q.target {
        VisibilityTarget::Source => settings.enabled = q.enabled,
        VisibilityTarget::Package { package } => {
            if !skills.iter().any(|skill| skill.package == package) {
                return Err(SkillError::NotFound.into());
            }
            if q.enabled {
                settings.disabled_packages.remove(&package);
            } else {
                settings.disabled_packages.insert(package);
            }
        }
        VisibilityTarget::Skill { package, name } => {
            if !skills
                .iter()
                .any(|skill| skill.package == package && skill.name == name)
            {
                return Err(SkillError::NotFound.into());
            }
            let key = format!("{package}/{name}");
            if q.enabled {
                settings.disabled_skills.remove(&key);
            } else {
                settings.disabled_skills.insert(key);
            }
        }
    }
    Ok(Json(s.configure(&source, q.generation, settings).await?))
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

#[cfg(test)]
mod read_only_routes_tests {
    use super::*;
    use crate::database::{Database, DatabaseSettings};

    #[tokio::test]
    async fn private_routes_exclude_skill_editing_and_require_github_import() {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        let store = SkillStore::new(db.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let app = router(store, "fixture-service-token").unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for path in [
            "/private/skills/permissions",
            "/private/skills/permissions/client",
            "/private/skills/sources/catalog/stage",
            "/private/skills/sources/catalog/draft",
            "/private/skills/sources/catalog/activate",
            "/private/skills/sources/catalog/export",
            "/private/skills/sources/catalog/revision",
            "/private/skills/sources/catalog/upstream",
        ] {
            let response = client
                .get(format!("{root}{path}"))
                .bearer_auth("fixture-service-token")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND, "{path}");
        }
        let local = serde_json::json!({"id":"local-new","kind":"local","repository":"","marketplace_root":""});
        let denied = client
            .post(format!("{root}/private/skills/sources"))
            .bearer_auth("fixture-service-token")
            .json(&local)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
        let github = serde_json::json!({"id":"catalog","kind":"github","repository":"Example/Workflow","marketplace_root":""});
        let created = client
            .post(format!("{root}/private/skills/sources"))
            .bearer_auth("fixture-service-token")
            .json(&github)
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), reqwest::StatusCode::OK);
        let stale_import = client
            .post(format!("{root}/private/skills/sources/catalog/import"))
            .bearer_auth("fixture-service-token")
            .json(&serde_json::json!({"generation":123}))
            .send()
            .await
            .unwrap();
        assert_eq!(stale_import.status(), reqwest::StatusCode::CONFLICT);
        let pending_visibility = client
            .put(format!("{root}/private/skills/sources/catalog/visibility"))
            .bearer_auth("fixture-service-token")
            .json(&serde_json::json!({"generation":0,"target":{"kind":"source"},"enabled":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(pending_visibility.status(), reqwest::StatusCode::NOT_FOUND);
        server.abort();
        db.close().await;
    }
}
