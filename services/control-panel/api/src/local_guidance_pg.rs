//! Local-only PostgreSQL guidance integration. Uses the real shared Hand repository.
use axum::{
    Json,
    body::{Body, to_bytes},
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use briareus_guidance::{
    instructions::{Snapshot, UserUpdate, valid},
    storage::GuidanceRepository,
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::BTreeMap, sync::Arc};

pub(super) struct PgGuidance {
    repositories: BTreeMap<String, GuidanceRepository>,
}
const ACTOR: &str = "local-ui-fixture-user";

async fn prepare_repository(pool: &PgPool, schema: &str) -> anyhow::Result<GuidanceRepository> {
    let repo = GuidanceRepository::new(pool.clone(), schema).map_err(anyhow::Error::msg)?;
    let mut tx = pool.begin().await?;
    let sql = format!("CREATE SCHEMA IF NOT EXISTS {schema}");
    sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&mut *tx)
        .await?;
    repo.prepare(&mut tx).await?;
    tx.commit().await?;
    Ok(repo)
}

pub(super) async fn connect() -> anyhow::Result<Option<Arc<PgGuidance>>> {
    let Ok(url) = std::env::var("BRIAREUS_LOCAL_GUIDANCE_PG_URL") else {
        return Ok(None);
    };
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await?;
    let mut repositories = BTreeMap::new();
    for (hand, schema) in [
        ("analysis-g", "analysis_g"),
        ("grafana", "grafana"),
        ("server", "server"),
        ("github", "github_hand"),
        ("gitlab", "gitlab_hand"),
    ] {
        repositories.insert(hand.into(), prepare_repository(&pool, schema).await?);
    }
    Ok(Some(Arc::new(PgGuidance { repositories })))
}

fn selected_target(uri: &Uri) -> String {
    let mut tool = String::new();
    let mut operation = String::new();
    for (name, value) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        match name.as_ref() {
            "tool" => tool = value.into_owned(),
            "operation" => operation = value.into_owned(),
            _ => {}
        }
    }
    if tool.is_empty() {
        String::new()
    } else if operation.is_empty() {
        format!("tool:{tool}")
    } else {
        format!("operation:{tool}/{operation}")
    }
}

fn route(uri: &Uri) -> Option<(&str, &str, String)> {
    let path = uri.path().strip_prefix("/api/guidance/")?;
    let mut parts = path.split('/');
    let hand = parts.next()?;
    let action = parts.next().unwrap_or("");
    let extra = parts.next();
    if (extra.is_some() && !(action == "settings" && extra == Some("default")))
        || parts.next().is_some()
    {
        return None;
    }
    let action = if extra == Some("default") {
        "settings/default"
    } else {
        action
    };
    let target = selected_target(uri);
    Some((hand, action, target))
}

fn snapshot_used(rows: &BTreeMap<String, Snapshot>, key: &str) -> usize {
    rows.get(key)
        .map(|row| briareus_guidance::budget::used(&row.entries))
        .unwrap_or(0)
}

async fn profile_data(repo: &GuidanceRepository, key: &str) -> Result<Value, sqlx::Error> {
    let base_key = format!("base:{key}");
    let base = repo
        .read("__base__", std::slice::from_ref(&base_key))
        .await?;
    let user = repo.read(ACTOR, &[key.into()]).await?;
    let limit = repo.limit_for(key).await?;
    let base_used = snapshot_used(&base, &base_key);
    let user_used = snapshot_used(&user, key);
    Ok(
        json!({"developer":{"instructions":"Local PostgreSQL fixture","guide":"Real repository, synthetic catalog","description":null},
        "base":base.get(&base_key).cloned().unwrap_or_default(),"user":user.get(key).cloned().unwrap_or_default(),
        "max_chars":limit,"base_used":base_used,
        "user_used":user_used,
        "tools":[{"name":"get_help","operations":[]},{"name":"project_session","operations":["open_project","close_project"]}] }),
    )
}

async fn tool_table_data(repo: &GuidanceRepository) -> Result<Value, sqlx::Error> {
    let names = ["project_session"];
    let targets: Vec<_> = names.iter().map(|name| format!("tool:{name}")).collect();
    let base_targets: Vec<_> = targets
        .iter()
        .map(|target| format!("base:{target}"))
        .collect();
    let base = repo.read("__base__", &base_targets).await?;
    let user = repo.read(ACTOR, &targets).await?;
    Ok(
        json!({"tools": names.iter().zip(targets.iter()).map(|(name, target)| json!({
        "name": name,
        "base": base.get(&format!("base:{target}")).cloned().unwrap_or_default(),
        "user": user.get(target).cloned().unwrap_or_default()
    })).collect::<Vec<_>>() }),
    )
}

async fn read_tool_table(repo: &GuidanceRepository) -> Response {
    match tool_table_data(repo).await {
        Ok(data) => Json(data).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn read_profile(repo: &GuidanceRepository, key: &str) -> Response {
    match profile_data(repo, key).await {
        Ok(data) => Json(data).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn decode_json(body: Body) -> Result<Value, StatusCode> {
    let bytes = to_bytes(body, 32768)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)
}

async fn total_after(
    repo: &GuidanceRepository,
    owner: &str,
    target: &str,
    entries: &[briareus_guidance::instructions::Item],
) -> Result<(usize, usize), sqlx::Error> {
    let plain = target.strip_prefix("base:").unwrap_or(target);
    let (base, user) = repo.target_usage(plain).await?;
    let total = if owner == "__base__" {
        briareus_guidance::budget::used(entries) + user
    } else {
        base + briareus_guidance::budget::used(entries)
    };
    Ok((total, repo.limit_for(plain).await?))
}

async fn persist_checked(
    repo: &GuidanceRepository,
    key: &str,
    base: bool,
    entries: &[briareus_guidance::instructions::Item],
) -> Result<(), StatusCode> {
    let owner = if base { "__base__" } else { ACTOR };
    let target = if base {
        format!("base:{key}")
    } else {
        key.to_owned()
    };
    let Ok((total, limit)) = total_after(repo, owner, &target, entries).await else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    if total > limit {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if repo.replace(owner, &target, entries).await.is_err() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(())
}

async fn persist_update(
    repo: &GuidanceRepository,
    key: &str,
    base: bool,
    payload: UserUpdate,
) -> Response {
    if !valid(&payload.entries) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if let Err(status) = persist_checked(repo, key, base, &payload.entries).await {
        return status.into_response();
    }
    Json(Snapshot {
        entries: payload.entries,
    })
    .into_response()
}

async fn update(repo: &GuidanceRepository, key: &str, base: bool, body: Body) -> Response {
    let Ok(value) = decode_json(body).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(payload) = serde_json::from_value::<UserUpdate>(value) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    persist_update(repo, key, base, payload).await
}

async fn update_limit(
    repo: &GuidanceRepository,
    target: &str,
    default: bool,
    body: Body,
) -> Response {
    let Ok(value) = decode_json(body).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(limit) = value.get("max_chars").and_then(Value::as_u64) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if limit == 0 || limit > 1_000_000 {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let result = if default {
        repo.set_limit(limit as usize).await
    } else {
        repo.set_target_limit(target, limit as usize).await
    };
    if result.is_err() {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    Json(json!({"max_chars":limit})).into_response()
}

async fn settings(
    repo: &GuidanceRepository,
    target: &str,
    default: bool,
    method: Method,
    body: Body,
) -> Response {
    match method {
        Method::GET => read_limit(repo, target, default).await,
        Method::PUT => update_limit(repo, target, default, body).await,
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn read_limit(repo: &GuidanceRepository, target: &str, default: bool) -> Response {
    let result = if default {
        repo.limit().await
    } else {
        repo.limit_for(target).await
    };
    match result {
        Ok(limit) => Json(json!({"max_chars":limit})).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

pub(super) async fn handle(pg: &PgGuidance, req: axum::extract::Request) -> Response {
    let Some((hand, action, key)) = route(req.uri()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(repo) = pg.repositories.get(hand) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match (req.method(), action) {
        (&Method::GET, "") => read_profile(repo, &key).await,
        (&Method::GET, "tools") => read_tool_table(repo).await,
        (&Method::PUT, "") => update(repo, &key, false, req.into_body()).await,
        (&Method::PUT, "base") => update(repo, &key, true, req.into_body()).await,
        (_, "settings") => settings(repo, &key, false, req.method().clone(), req.into_body()).await,
        (_, "settings/default") => {
            settings(repo, &key, true, req.method().clone(), req.into_body()).await
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}
