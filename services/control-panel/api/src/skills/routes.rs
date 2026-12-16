//! Preserve the admitted browser API; all domain operations run in Skills Manager.
use super::{ForwardRequest, SkillsClient};
use crate::{
    admin::{AdminState, ApiError},
    internal::InternalState,
};
use axum::{
    Router,
    extract::{Request, State},
    response::Response,
    routing::{get, post, put},
};

pub(crate) fn admin_routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/skills/sources", get(admin).post(admin))
        .route("/admin/api/skills/sources/{source}", get(admin))
        .route("/admin/api/skills/sources/{source}/import", post(admin))
        .route("/admin/api/skills/sources/{source}/sync", post(admin))
        .route("/admin/api/skills/sources/{source}/visibility", put(admin))
        .merge(source_settings_routes())
        .merge(source_review_routes())
}

fn source_settings_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/skills/sources/{source}/polling",
            get(admin).put(admin),
        )
        .route(
            "/admin/api/skills/sources/{source}/webhook",
            get(admin).put(admin),
        )
}

fn source_review_routes() -> Router<AdminState> {
    Router::new()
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
fn needs_operator(from: &str, suffix: &str, method: &axum::http::Method) -> bool {
    from == "/admin/api/skills/"
        && (suffix.ends_with("/import")
            || suffix.ends_with("/sync")
            || (method == axum::http::Method::PUT
                && (suffix.ends_with("/webhook") || suffix.ends_with("/polling"))))
}

fn operator_identity(
    parts: &axum::http::request::Parts,
    from: &str,
    suffix: &str,
) -> Result<Option<String>, ApiError> {
    if !needs_operator(from, suffix, &parts.method) {
        return Ok(None);
    }
    let principal = parts
        .extensions
        .get::<crate::identity::Principal>()
        .ok_or_else(|| ApiError::validation("verified operator required"))?;
    Ok(Some(briareus_skills_contracts::principal_key(
        &principal.subject,
        &principal.client_id,
    )))
}

async fn bounded_body(body: axum::body::Body) -> Result<axum::body::Bytes, ApiError> {
    axum::body::to_bytes(body, 16 * 1024 * 1024)
        .await
        .map_err(|_| ApiError::validation("invalid request body"))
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
    let body = bounded_body(body).await?;
    let operator = operator_identity(&parts, from, suffix)?;
    client
        .forward(ForwardRequest {
            method: parts.method,
            path: &path,
            query: parts.uri.query(),
            body,
            operator: operator.as_deref(),
        })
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
