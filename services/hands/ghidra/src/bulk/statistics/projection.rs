//! A generation owns one set of already classified module rows. Filtering never
//! reopens programs or interprets evidence on the HTTP read path.
use super::*;
use std::sync::Arc;

struct Row {
    fingerprint: [u8; 32],
    data: Value,
}

pub(super) struct Projection {
    rows: BTreeMap<String, Arc<Row>>,
    started: u64,
    observed: u64,
    pub(super) busy: BTreeSet<String>,
    copies: Value,
    changes: Vec<Value>,
    pub(super) bytes: usize,
    pub(super) cache: Option<crate::view_cache::Scope>,
}

fn within(path: &str, root: &str) -> bool {
    root == "/" || path == root || path.strip_prefix(root).is_some_and(|s| s.starts_with('/'))
}

impl Projection {
    pub fn build(
        previous: Option<&Self>,
        snapshot: Snapshot,
        paths: &BTreeSet<String>,
        copies: Value,
    ) -> Result<Self, EngineError> {
        let (started, observed) = (snapshot.started, snapshot.observed);
        let rows = merge_rows(previous, snapshot, paths)?;
        let busy = busy_paths(&rows);
        let changes = recent(previous, &rows, observed);
        let bytes = rows
            .iter()
            .map(|(path, r)| path.len() + r.data.to_string().len() + 128)
            .sum();
        Ok(Self {
            bytes,
            changes,
            cache: None,
            busy,
            rows,
            started,
            observed,
            copies,
        })
    }

    pub fn contains(&self, path: &str) -> bool {
        self.rows.contains_key(path)
    }

    pub async fn cached(&self, project: &str, scope: &Scope) -> Result<Value, EngineError> {
        let Some(cache) = &self.cache else {
            return self.select(project, scope);
        };
        let key = serde_json::to_string(scope).map_err(|_| protocol())?;
        if let Some(hit) = cache.get(&key).await {
            return Ok(hit);
        }
        let result = self.select(project, scope)?;
        cache.put(&key, &result).await;
        Ok(result)
    }

    pub fn select(&self, project: &str, scope: &Scope) -> Result<Value, EngineError> {
        let mut view = Snapshot {
            totals: empty(),
            started: self.started,
            observed: self.observed,
            ..Default::default()
        };
        view.digest
            .update(json!([project, scope.deduplicate]).to_string());
        self.populate(&mut view, scope)?;
        let changes = self.visible_changes(&view);
        let mut reply = view.finish(project);
        reply["recent_changes"] = Value::Array(changes);
        reply["completed_copies"] = self.copies.clone();
        Ok(reply)
    }

    fn populate(&self, view: &mut Snapshot, scope: &Scope) -> Result<(), EngineError> {
        if scope.paths.is_empty() {
            for (path, row) in &self.rows {
                if within(path, &scope.tree) {
                    append(view, scope, path, Some(row))?;
                }
            }
        } else {
            for path in &scope.paths {
                append(view, scope, path, self.rows.get(path).map(Arc::as_ref))?;
            }
        }
        Ok(())
    }
    fn visible_changes(&self, view: &Snapshot) -> Vec<Value> {
        let shown: BTreeSet<_> = view
            .modules
            .iter()
            .filter_map(|row| row["path"].as_str())
            .collect();
        self.changes
            .iter()
            .filter(|event| event["path"].as_str().is_some_and(|p| shown.contains(p)))
            .take(100)
            .cloned()
            .collect()
    }
}

type Rows = BTreeMap<String, Arc<Row>>;
fn busy_paths(rows: &Rows) -> BTreeSet<String> {
    rows.iter()
        .filter(|(_, row)| row.data["unavailable"] == "busy")
        .map(|(path, _)| path.clone())
        .collect()
}

fn merge_rows(
    previous: Option<&Projection>,
    snapshot: Snapshot,
    paths: &BTreeSet<String>,
) -> Result<Rows, EngineError> {
    let mut rows = if paths.is_empty() {
        BTreeMap::new()
    } else if &snapshot.paths == paths {
        previous.ok_or_else(protocol)?.rows.clone()
    } else {
        return Err(protocol());
    };
    let mut keys = snapshot.fingerprints.ok_or_else(protocol)?;
    for data in snapshot.modules.into_iter().chain(snapshot.unavailable) {
        let path = module_path(&data)?;
        let fingerprint = keys.remove(path).ok_or_else(protocol)?;
        rows.insert(path.to_owned(), Arc::new(Row { fingerprint, data }));
    }
    if !keys.is_empty() {
        return Err(protocol());
    }
    Ok(rows)
}

fn module_path(data: &Value) -> Result<&str, EngineError> {
    data["path"]
        .as_str()
        .filter(|p| path_ok(p))
        .ok_or_else(protocol)
}

// Deltas are scoped to this in-memory generation and never contain evidence text.
fn recent(before: Option<&Projection>, rows: &BTreeMap<String, Arc<Row>>, at: u64) -> Vec<Value> {
    let Some(prior) = before else {
        return Vec::new();
    };
    let changed = rows
        .iter()
        .filter_map(|(path, row)| difference(path, prior.rows.get(path)?, row, at));
    let retained = prior
        .changes
        .iter()
        .filter(|event| retain(event, prior, rows, at))
        .cloned();
    changed.chain(retained).take(256).collect()
}

fn difference(path: &str, old: &Arc<Row>, row: &Arc<Row>, at: u64) -> Option<Value> {
    if Arc::ptr_eq(old, row) || !same_file(&old.data, &row.data) {
        return None;
    }
    let fields: Vec<_> = empty()
        .keys()
        .filter_map(|&field| {
            let a = old.data["counts"][field].as_u64()?;
            let b = row.data["counts"][field].as_u64()?;
            (a != b).then(|| json!({"field":field,"before":a,"after":b}))
        })
        .collect();
    (!fields.is_empty()).then(|| json!({"path":path,"observed_ms":at,"changes":fields}))
}

fn retain(event: &Value, prior: &Projection, rows: &Rows, at: u64) -> bool {
    let Some(path) = event["path"].as_str() else {
        return false;
    };
    let (Some(a), Some(b)) = (prior.rows.get(path), rows.get(path)) else {
        return false;
    };
    same_file(&a.data, &b.data)
        && event["observed_ms"]
            .as_u64()
            .is_some_and(|t| at.saturating_sub(t) <= 86_400_000)
}
fn same_file(a: &Value, b: &Value) -> bool {
    a["file_id"].is_string() && a["file_id"] == b["file_id"]
}

fn append(
    view: &mut Snapshot,
    scope: &Scope,
    path: &str,
    row: Option<&Row>,
) -> Result<(), EngineError> {
    if !view.paths.insert(path.to_owned()) {
        return Err(protocol());
    }
    if scope
        .exclude_paths
        .iter()
        .any(|prefix| within(path, prefix))
    {
        let excluded = json!({"path":path,"excluded":true});
        view.digest.update(excluded.to_string());
        view.excluded.push(excluded);
        return Ok(());
    }
    include(view, scope, path, row)
}
fn include(
    view: &mut Snapshot,
    scope: &Scope,
    path: &str,
    row: Option<&Row>,
) -> Result<(), EngineError> {
    let Some(row) = row else {
        record_missing(view, path);
        return Ok(());
    };
    view.digest.update(row.fingerprint);
    if row.data["unavailable"].is_string() {
        view.unavailable.push(row.data.clone());
    } else if scope.deduplicate
        && let Some(original) = view.duplicate(&row.data, path)
    {
        view.excluded
            .push(json!({"path":path,"duplicate_of":original}));
    } else {
        accumulate(view, row)?;
        view.modules.push(row.data.clone());
    }
    Ok(())
}
fn accumulate(view: &mut Snapshot, row: &Row) -> Result<(), EngineError> {
    for (key, n) in &mut view.totals {
        let value = row.data["counts"][*key].as_u64().ok_or_else(protocol)?;
        *n = n.checked_add(value).ok_or_else(protocol)?;
    }
    Ok(())
}

fn record_missing(view: &mut Snapshot, path: &str) {
    let absent = json!({"path":path,"unavailable":"missing"});
    view.digest.update(absent.to_string());
    view.unavailable.push(absent);
}
