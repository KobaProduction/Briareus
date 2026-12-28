use crate::{Action, Queue};
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

async fn auth(
    State(expected): State<Arc<str>>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let mut headers = req.headers().get_all("authorization").iter();
    let actual = headers.next().and_then(|v| v.to_str().ok());
    if headers.next().is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !actual.is_some_and(|a| {
        bool::from(subtle::ConstantTimeEq::ct_eq(
            a.as_bytes(),
            expected.as_bytes(),
        ))
    }) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(req).await)
}

pub fn router(queue: Queue, token: &str) -> Router {
    if token.trim().is_empty() {
        return Router::new();
    }
    let key: Arc<str> = format!("Bearer {token}").into();
    Router::new()
        .route("/internal/scheduler/jobs", get(list))
        .route("/internal/scheduler/jobs/{id}", get(history).post(change))
        .layer(middleware::from_fn_with_state(key, auth))
        .with_state(queue)
}

async fn list(State(queue): State<Queue>) -> Result<Json<Value>, StatusCode> {
    let jobs = queue
        .list()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(json!({"owner":queue.owner(),"jobs":jobs})))
}

async fn history(
    State(queue): State<Queue>,
    Path(id): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let runs = queue
        .history(&id)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(json!({"runs":runs})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    revision: i64,
    command: Action,
}

async fn change(
    State(queue): State<Queue>,
    Path(id): Path<String>,
    Json(edit): Json<Edit>,
) -> Result<Json<Value>, StatusCode> {
    queue
        .act(&id, edit.revision, edit.command)
        .await
        .map_err(|error| match error.downcast_ref::<sqlx::Error>() {
            None if error.is::<std::io::Error>() => StatusCode::SERVICE_UNAVAILABLE,
            None | Some(sqlx::Error::RowNotFound) => StatusCode::CONFLICT,
            Some(_) => StatusCode::SERVICE_UNAVAILABLE,
        })?;
    Ok(Json(json!({"ok":true})))
}
