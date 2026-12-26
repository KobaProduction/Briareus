//! Synthetic, in-memory guidance owner for the feature-gated local UI rig only.
//! No production Hand, PostgreSQL, OIDC or authorization contract is replaced.
use axum::{
    Json,
    body::{Body, to_bytes},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use briareus_guidance::instructions::{Snapshot, UserUpdate};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::Mutex;

#[derive(Default)]
pub(super) struct FixtureGuidance {
    pub limit: usize,
    pub target_limits: BTreeMap<String, usize>,
    pub base: BTreeMap<String, Snapshot>,
    pub user: BTreeMap<String, Snapshot>,
}

fn selection(uri: &axum::http::Uri) -> String {
    let mut tool = String::new();
    let mut operation = String::new();
    for (name, value) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        match name.as_ref() {
            "tool" => tool = value.into_owned(),
            "operation" => operation = value.into_owned(),
            _ => {}
        }
    }
    format!("{tool}/{operation}")
}

fn fixture_tools() -> Value {
    json!([
        {"name":"get_help","operations":[]},
        {"name":"project_session","operations":["open_project","close_project"]},
        {"name":"terminal_exec","operations":[]}
    ])
}

fn profile(state: &FixtureGuidance, key: &str) -> Value {
    json!({
        "developer":{"instructions":"Call get_help for the Hand guide.",
            "guide":"Local synthetic guide. Not a real owner Hand.","description":null},
        "base":state.base.get(key).cloned().unwrap_or_default(),
        "user":state.user.get(key).cloned().unwrap_or_default(),
        "max_chars":state.target_limits.get(key).copied().unwrap_or(state.limit),
        "base_used":state.base.get(key).map(|row| briareus_guidance::budget::used(&row.entries)).unwrap_or(0),
        "user_used":state.user.get(key).map(|row| briareus_guidance::budget::used(&row.entries)).unwrap_or(0),
        "tools":fixture_tools()
    })
}

fn tool_table(state: &FixtureGuidance, hand: &str) -> Value {
    let names = ["project_session", "terminal_exec"];
    json!({"tools": names.iter().map(|name| {
        let key = format!("{hand}:{name}/");
        json!({"name":name,
            "base":state.base.get(&key).cloned().unwrap_or_default(),
            "user":state.user.get(&key).cloned().unwrap_or_default()})
    }).collect::<Vec<_>>()})
}

fn rows_mut(state: &mut FixtureGuidance, base: bool) -> &mut BTreeMap<String, Snapshot> {
    if base {
        &mut state.base
    } else {
        &mut state.user
    }
}

fn fixture_target_usage(state: &FixtureGuidance, key: &str) -> usize {
    let used = |rows: &BTreeMap<String, Snapshot>| {
        rows.get(key)
            .map(|row| briareus_guidance::budget::used(&row.entries))
            .unwrap_or(0)
    };
    used(&state.base) + used(&state.user)
}

fn rollback_entry(state: &mut FixtureGuidance, key: String, base: bool, old: Option<Snapshot>) {
    let rows = rows_mut(state, base);
    if let Some(old) = old {
        rows.insert(key, old);
    } else {
        rows.remove(&key);
    }
}

fn save_entries(
    state: &mut FixtureGuidance,
    key: String,
    base: bool,
    entries: Vec<briareus_guidance::instructions::Item>,
) -> Response {
    let old = rows_mut(state, base).insert(
        key.clone(),
        Snapshot {
            entries: entries.clone(),
        },
    );
    let limit = state
        .target_limits
        .get(&key)
        .copied()
        .unwrap_or(state.limit);
    if fixture_target_usage(state, &key) > limit {
        rollback_entry(state, key, base, old);
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    Json(json!({"entries":entries})).into_response()
}

async fn update_entries(
    state: &mut FixtureGuidance,
    key: String,
    base: bool,
    body: Body,
) -> Response {
    let Ok(bytes) = to_bytes(body, 32768).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(payload) = serde_json::from_slice::<UserUpdate>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !briareus_guidance::instructions::valid(&payload.entries) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    save_entries(state, key, base, payload.entries)
}

async fn update_limit(
    state: &mut FixtureGuidance,
    key: &str,
    default: bool,
    body: Body,
) -> Response {
    let Ok(bytes) = to_bytes(body, 32768).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(limit) = value.get("max_chars").and_then(Value::as_u64) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if limit == 0 || limit > 1_000_000 {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if default {
        state.limit = limit as usize;
    } else {
        state.target_limits.insert(key.into(), limit as usize);
    }
    Json(json!({"max_chars":limit})).into_response()
}

fn parse_route(uri: &axum::http::Uri) -> Option<(String, String)> {
    let path = uri.path().strip_prefix("/api/guidance/")?;
    let mut parts = path.split('/');
    let hand = parts.next()?;
    let action = parts.next().unwrap_or("");
    let extra = parts.next();
    if !["analysis-g", "grafana", "server", "github", "gitlab"].contains(&hand)
        || (extra.is_some() && !(action == "settings" && extra == Some("default")))
        || parts.next().is_some()
    {
        return None;
    }
    let action = if extra == Some("default") {
        "settings/default"
    } else {
        action
    };
    Some((format!("{hand}:{}", selection(uri)), action.to_owned()))
}

async fn dispatch_fixture(
    data: &mut FixtureGuidance,
    key: String,
    action: String,
    req: axum::extract::Request,
) -> Response {
    match (req.method(), action.as_str()) {
        (&Method::GET, "") => Json(profile(data, &key)).into_response(),
        (&Method::GET, "tools") => {
            Json(tool_table(data, key.split(':').next().unwrap_or_default())).into_response()
        }
        (&Method::PUT, "") => update_entries(data, key, false, req.into_body()).await,
        (&Method::PUT, "base") => update_entries(data, key, true, req.into_body()).await,
        (&Method::GET, "settings") => {
            Json(json!({"max_chars":data.target_limits.get(&key).copied().unwrap_or(data.limit)}))
                .into_response()
        }
        (&Method::PUT, "settings") => update_limit(data, &key, false, req.into_body()).await,
        (&Method::GET, "settings/default") => Json(json!({"max_chars":data.limit})).into_response(),
        (&Method::PUT, "settings/default") => update_limit(data, &key, true, req.into_body()).await,
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

pub(super) async fn handle(
    state: &Mutex<FixtureGuidance>,
    req: axum::extract::Request,
) -> Response {
    let Some((key, action)) = parse_route(req.uri()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut data = state.lock().await;
    if data.limit == 0 {
        data.limit = 200;
    }
    dispatch_fixture(&mut data, key, action, req).await
}
