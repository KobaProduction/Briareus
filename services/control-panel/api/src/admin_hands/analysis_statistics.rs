//! Read-only projection of Ghidra coverage and the retained project copy journal.
use super::{ghidra_reads, valid_id};
use crate::admin::{AdminState, ApiError};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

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
    paths: Option<String>,
}

pub(crate) fn path_ok(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 512
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path[1..]
            .split('/')
            .all(|segment| !matches!(segment.trim(), "" | "." | ".."))
}

impl Scope {
    fn exclusions(&self) -> Result<Vec<&str>, ApiError> {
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
        Ok(exclude)
    }

    fn exact_paths(&self) -> Result<Vec<&str>, ApiError> {
        let Some(input) = &self.paths else {
            return Ok(vec![]);
        };
        let tree = self.tree.as_deref().unwrap_or("/");
        let prefix = format!("{tree}/");
        let paths: Vec<_> = input.split('\n').collect();
        // Duplicates may be owned by a different path in the full selection.
        if self.deduplicate
            || paths.len() > 64
            || paths.iter().any(|p| !path_ok(p))
            || (tree != "/" && paths.iter().any(|p| !p.starts_with(&prefix)))
            || paths.iter().collect::<BTreeSet<_>>().len() != paths.len()
        {
            return Err(ApiError::validation("Invalid statistics module selection"));
        }
        Ok(paths)
    }

    fn arguments(&self, id: &str, paths: &[&str]) -> Result<Value, ApiError> {
        let mut args = json!({
            "project_id":id,"tree":self.tree.as_deref().unwrap_or("/"),
            "deduplicate":self.deduplicate,"exclude_paths":self.exclusions()?
        });
        if !paths.is_empty() {
            args["paths"] = json!(paths);
        }
        Ok(args)
    }
}

async fn statistics(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(q): Query<Scope>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    let paths = q.exact_paths()?;
    let args = q.arguments(&id, &paths)?;
    let snapshot = ghidra_reads::statistics(&s, args).await?;
    finish_statistics(&s, &id, &paths, snapshot)
}

fn finish_statistics(
    s: &AdminState,
    id: &str,
    paths: &[&str],
    mut snapshot: Value,
) -> Result<Json<Value>, ApiError> {
    if snapshot["pending"] == true {
        return pending_statistics(s, id, &snapshot);
    }
    if !valid_selection(&snapshot, id, paths) {
        return Err(ApiError::provider());
    }
    if !valid_history(&snapshot) {
        return Err(ApiError::provider());
    }
    normalize_copies(&mut snapshot);
    snapshot["live_available"] = json!(s.core.events.statistics_online());
    snapshot["incremental"] = json!(!paths.is_empty());
    Ok(Json(snapshot))
}

fn pending_statistics(s: &AdminState, id: &str, snapshot: &Value) -> Result<Json<Value>, ApiError> {
    if snapshot["project_id"] != id || snapshot["refreshing"] != true {
        return Err(ApiError::provider());
    }
    let mut result = json!({"project_id": id, "pending": true, "refreshing": true,
        "live_available": s.core.events.statistics_online()});
    if let Some(task) = snapshot.get("task") {
        result["task"] = task.clone();
    }
    Ok(Json(result))
}

fn normalize_copies(snapshot: &mut Value) {
    let copies = &snapshot["completed_copies"];
    snapshot["completed_copies"] = match (
        copies["incoming"].as_u64(),
        copies["outgoing"].as_u64(),
        copies["incomplete"].as_bool(),
    ) {
        (Some(incoming), Some(outgoing), Some(incomplete)) => {
            json!({"incoming":incoming,"outgoing":outgoing,"incomplete":incomplete})
        }
        _ => Value::Null,
    };
}

fn valid_history(snapshot: &Value) -> bool {
    let Some(history) = snapshot.get("recent_changes") else {
        return true;
    };
    let Some(history) = history.as_array().filter(|rows| rows.len() <= 100) else {
        return false;
    };
    let paths = snapshot["modules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["path"].as_str())
        .collect::<BTreeSet<_>>();
    history
        .iter()
        .all(|event| valid_change_event(event, &paths))
}

fn valid_change_event(event: &Value, paths: &BTreeSet<&str>) -> bool {
    event["observed_ms"].is_u64()
        && event["path"].as_str().is_some_and(|p| paths.contains(p))
        && event["changes"].as_array().is_some_and(|changes| {
            changes.iter().all(|change| {
                change["field"]
                    .as_str()
                    .is_some_and(|field| COUNT_FIELDS.contains(&field))
                    && change["before"].is_u64()
                    && change["after"].is_u64()
            })
        })
}

// A partial response is a patch, never an authoritative project total.
// Require exactly one result per requested path, including unavailable rows.
fn valid_selection(v: &Value, id: &str, paths: &[&str]) -> bool {
    if v["project_id"] != id || !valid_snapshot(v) {
        return false;
    }
    if paths.is_empty() {
        return true;
    }
    let returned = ["modules", "excluded", "unavailable"]
        .into_iter()
        .flat_map(|key| v[key].as_array().into_iter().flatten())
        .filter_map(|row| row["path"].as_str())
        .collect::<BTreeSet<_>>();
    v["selected_programs"] == paths.len() && returned == paths.iter().copied().collect()
}

pub(super) const COUNT_FIELDS: [&str; 12] = [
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
