//! Read-only projection of Ghidra coverage and the retained project copy journal.
use super::{object, valid_id};
use crate::admin::{AdminState, ApiError};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) fn routes() -> Router<AdminState> {
    Router::new().route(
        "/admin/api/analysis/projects/{id}/statistics",
        get(statistics),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    tree: Option<String>,
    #[serde(default)]
    deduplicate: bool,
    #[serde(default)]
    exclude: String,
}

fn path_ok(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 512
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path[1..]
            .split('/')
            .all(|segment| !matches!(segment.trim(), "" | "." | ".."))
}

impl Scope {
    fn arguments(&self, id: &str) -> Result<Value, ApiError> {
        let tree = self.tree.as_deref().unwrap_or("/");
        let exclude: Vec<_> = self
            .exclude
            .lines()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        if (tree != "/" && !path_ok(tree))
            || exclude.len() > 128
            || !exclude.iter().all(|p| path_ok(p))
        {
            return Err(ApiError::validation("Invalid project statistics scope"));
        }
        Ok(
            json!({"project_id":id,"tree":tree,"deduplicate":self.deduplicate,"exclude_paths":exclude}),
        )
    }
}

async fn copies(s: &AdminState, id: &str) -> Option<Value> {
    let args = json!({"project_id":id,"limit":1,"offset":0,"compact":true});
    let call = s.hands.call("ghidra", "job_list", args);
    let response = tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .ok()?
        .ok()?;
    if response["project_id"] != id || response["journal_healthy"] != true {
        return None;
    }
    let summary = &response["completed_copies"];
    Some(
        json!({"incoming":summary["incoming"].as_u64()?,"outgoing":summary["outgoing"].as_u64()?,
        "incomplete":summary["incomplete"].as_bool()?}),
    )
}

async fn statistics(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(q): Query<Scope>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    let args = q.arguments(&id)?;
    let call = s.hands.call("ghidra", "project_statistics", args);
    let (result, transfers) = tokio::join!(call, copies(&s, &id));
    let mut snapshot = object(result?)?;
    if snapshot["project_id"] != id || !valid_snapshot(&snapshot) {
        return Err(ApiError::provider());
    }
    snapshot["completed_copies"] = json!(transfers);
    Ok(Json(snapshot))
}

const COUNT_FIELDS: [&str; 12] = [
    "functions",
    "semantic_named",
    "eligible",
    "covered",
    "unnamed",
    "hypothesis",
    "strong_hypothesis",
    "traced",
    "invalid_evidence",
    "unclassified",
    "entry",
    "forwarders",
];

fn valid_counts(v: &Value) -> bool {
    COUNT_FIELDS.iter().all(|key| v[*key].is_u64())
        && v["covered"].as_u64() <= v["eligible"].as_u64()
        && v["eligible"].as_u64() <= v["functions"].as_u64()
        && ["coverage_percent", "named_percent"].iter().all(|key| {
            v.get(key).is_some_and(|p| {
                if v["eligible"] == 0 {
                    p.is_null()
                } else {
                    p.as_f64().is_some_and(|p| (0.0..=100.0).contains(&p))
                }
            })
        })
}

fn valid_snapshot(v: &Value) -> bool {
    v["snapshot_version"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
        && v["started_ms"].is_u64()
        && v["observed_ms"].is_u64()
        && valid_counts(&v["totals"])
        && valid_rows(v)
}

fn valid_rows(v: &Value) -> bool {
    let (Some(modules), Some(excluded), Some(unavailable)) = (
        v["modules"].as_array(),
        v["excluded"].as_array(),
        v["unavailable"].as_array(),
    ) else {
        return false;
    };
    v["complete"] == unavailable.is_empty()
        && v["selected_programs"] == modules.len() + excluded.len() + unavailable.len()
        && v["totals"]["programs"] == modules.len()
        && valid_paths(modules, excluded, unavailable)
        && unavailable.iter().all(|row| row["unavailable"].is_string())
        && modules
            .iter()
            .all(|row| row["file_id"].is_string() && valid_counts(&row["counts"]))
}

fn valid_paths(modules: &[Value], excluded: &[Value], unavailable: &[Value]) -> bool {
    modules
        .iter()
        .chain(excluded)
        .chain(unavailable)
        .all(|row| row["path"].is_string())
}

#[test]
fn project_statistics_rejects_missing_version_or_incomplete_counts() {
    let mut snapshot: Value =
        serde_json::from_str(include_str!("../acceptance/statistics.json")).unwrap();
    assert!(valid_snapshot(&snapshot));
    for path in [
        "/snapshot_version",
        "/observed_ms",
        "/totals/eligible",
        "/modules/0/counts/covered",
    ] {
        let old = snapshot.pointer_mut(path).unwrap().take();
        assert!(!valid_snapshot(&snapshot), "missing {path}");
        *snapshot.pointer_mut(path).unwrap() = old;
    }
}
