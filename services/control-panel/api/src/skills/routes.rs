//! Preserve the admitted browser API; all domain operations run in Skills Manager.
use super::SkillsClient;
use crate::{
    admin::{AdminState, ApiError},
    internal::InternalState,
};
use axum::{
    Router,
    extract::{Request, State},
    response::Response,
    routing::{delete, get, post, put},
};

pub(crate) fn admin_routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/skills/permissions", get(admin))
        .route("/admin/api/skills/permissions/{client}", put(admin))
        .route("/admin/api/skills/sources", get(admin).post(admin))
        .route(
            "/admin/api/skills/sources/{source}",
            get(admin).delete(admin),
        )
        .route("/admin/api/skills/sources/{source}/stage", post(admin))
        .route("/admin/api/skills/sources/{source}/sync", post(admin))
        .route(
            "/admin/api/skills/sources/{source}/webhook",
            get(admin).put(admin),
        )
        .route("/admin/api/skills/sources/{source}/upstream", get(admin))
        .route("/admin/api/skills/sources/{source}/export", post(admin))
        .route("/admin/api/skills/sources/{source}/draft", post(admin))
        .route("/admin/api/skills/sources/{source}/activate", post(admin))
        .route("/admin/api/skills/sources/{source}/settings", put(admin))
        .route("/admin/api/skills/sources/{source}/revision", delete(admin))
        .route("/admin/api/skills/sources/{source}/review", get(admin))
        .route(
            "/admin/api/skills/sources/{source}/review/files",
            get(admin),
        )
        .route("/admin/api/skills/sources/{source}/review/read", get(admin))
}
// Transitional compatibility for existing internal consumers. These are only
// read proxies; Skills Manager itself never calls them.
pub(crate) fn internal_routes() -> Router<InternalState> {
    Router::new()
        .route("/internal/skills/sources", get(reader))
        .route("/internal/skills/sources/{source}/bootstrap", get(reader))
        .route("/internal/skills/sources/{source}/files", get(reader))
        .route("/internal/skills/sources/{source}/read", get(reader))
}
async fn relay(
    client: SkillsClient,
    request: Request,
    from: &str,
    to: &str,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    let suffix = parts
        .uri
        .path()
        .strip_prefix(from)
        .ok_or_else(|| ApiError::validation("invalid skill route"))?;
    let path = format!("{to}{suffix}");
    let body = axum::body::to_bytes(body, 16 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::validation("invalid request body"))?;
    let operator = if from == "/admin/api/skills/"
        && (suffix.starts_with("permissions/")
            || suffix.ends_with("/sync")
            || (parts.method == axum::http::Method::PUT && suffix.ends_with("/webhook")))
    {
        let principal = parts
            .extensions
            .get::<crate::identity::Principal>()
            .ok_or_else(|| ApiError::validation("verified operator required"))?;
        Some(briareus_skills_contracts::principal_key(
            &principal.subject,
            &principal.client_id,
        ))
    } else {
        None
    };
    client
        .forward(
            parts.method,
            &path,
            parts.uri.query(),
            body,
            operator.as_deref(),
        )
        .await
}
async fn admin(State(s): State<AdminState>, req: Request) -> Result<Response, ApiError> {
    relay(s.core.skills, req, "/admin/api/skills/", "/private/skills/").await
}
async fn reader(State(s): State<InternalState>, req: Request) -> Result<Response, ApiError> {
    relay(
        s.skills,
        req,
        "/internal/skills/",
        "/private/skills/readers/",
    )
    .await
}
