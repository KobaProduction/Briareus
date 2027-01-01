use super::*;
mod index;
pub(crate) use index::Index;
mod projection;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, serde::Serialize, Default)]
#[serde(deny_unknown_fields, default)]
struct Scope {
    tree: String,
    paths: Vec<String>,
    exclude_paths: Vec<String>,
    reference_paths: Vec<String>,
    deduplicate: bool,
}

impl Scope {
    fn parse(mut args: Args) -> Result<Self, EngineError> {
        if args
            .get("paths")
            .is_some_and(|v| v.as_array().is_none_or(Vec::is_empty))
        {
            return Err(invalid(
                "paths must contain at least one absolute program path",
            ));
        }
        args.entry("tree").or_insert(json!("/"));
        let mut scope: Self = serde_json::from_value(Value::Object(args))
            .map_err(|_| invalid("Invalid project scope"))?;
        scope.check_paths()?;
        scope.exclude_paths.extend(scope.reference_paths.clone());
        Ok(scope)
    }

    fn check_paths(&self) -> Result<(), EngineError> {
        if self.tree != "/" && !path_ok(&self.tree) {
            return Err(invalid("Invalid project folder"));
        }
        for list in [&self.paths, &self.exclude_paths, &self.reference_paths] {
            if list.len() > 4096 || list.iter().any(|p| !path_ok(p)) {
                return Err(invalid("Invalid path or too many paths"));
            }
        }
        let prefix = format!("{}/", self.tree);
        if self.tree != "/" && self.paths.iter().any(|p| !p.starts_with(&prefix)) {
            return Err(invalid("All exact paths must be inside tree"));
        }
        Ok(())
    }
}

type Counts = BTreeMap<&'static str, u64>;
const METRICS: [&str; 7] = [
    "functions",
    "unnamed",
    "entry",
    "forwarders",
    "eligible",
    "semantic_named",
    "invalid_evidence",
];

fn empty() -> Counts {
    METRICS
        .into_iter()
        .chain([
            "hypothesis",
            "strong_hypothesis",
            "traced",
            "unclassified",
            "covered",
        ])
        .map(|key| (key, 0))
        .collect()
}

fn increment(counts: &mut Counts, key: &'static str) {
    *counts.entry(key).or_default() += 1;
}

fn evidence(counts: &mut Counts, item: &Value) -> Result<(), EngineError> {
    let view = confidence::interpret(item)?;
    let label = match view["confidence"].as_str() {
        Some("hypothesis") => "hypothesis",
        Some("strong_hypothesis") => "strong_hypothesis",
        Some("traced") if view["verified_runtime_trace"] == true => "traced",
        _ => "invalid_evidence",
    };
    increment(counts, label);
    if label != "invalid_evidence" && item["eligible"] == true {
        increment(counts, "covered");
    }
    Ok(())
}

fn count(row: &mut Value) -> Result<Counts, EngineError> {
    let mut counts = empty();
    for key in METRICS {
        counts.insert(key, row[key].as_u64().ok_or_else(protocol)?);
    }
    let entries = row
        .as_object_mut()
        .and_then(|r| r.remove("evidence"))
        .ok_or_else(protocol)?;
    for item in entries.as_array().ok_or_else(protocol)? {
        evidence(&mut counts, item)?;
    }
    classify_remainder(&mut counts)?;
    Ok(counts)
}

fn classify_remainder(counts: &mut Counts) -> Result<(), EngineError> {
    let classified = counts["hypothesis"]
        + counts["strong_hypothesis"]
        + counts["traced"]
        + counts["invalid_evidence"];
    let unknown = counts["functions"]
        .checked_sub(classified)
        .ok_or_else(protocol)?;
    counts.insert("unclassified", unknown);
    Ok(())
}

fn metrics(counts: &Counts) -> Value {
    let mut output = json!(counts);
    let functions = counts["functions"];
    let annotated = counts["hypothesis"] + counts["strong_hypothesis"] + counts["traced"];
    output["all_covered"] = json!(annotated);
    output["special_covered"] = json!(annotated.saturating_sub(counts["covered"]));
    output["all_coverage_percent"] = json!(
        (functions > 0).then(|| (10000.0 * annotated as f64 / functions as f64).round() / 100.0)
    );
    let denominator = counts["eligible"];
    if denominator > 0 {
        let percent = |n: u64| (10000.0 * n as f64 / denominator as f64).round() / 100.0;
        output["coverage_percent"] = json!(percent(counts["covered"]));
        output["named_percent"] = json!(percent(counts["semantic_named"]));
    } else {
        output["coverage_percent"] = Value::Null;
        output["named_percent"] = Value::Null;
    }
    output
}

fn add(totals: &mut Counts, counts: &Counts) -> Result<(), EngineError> {
    for (&key, &value) in counts {
        let n = totals.entry(key).or_default();
        *n = n.checked_add(value).ok_or_else(protocol)?;
    }
    Ok(())
}

// The Java cursor pins one module revision. Never publish an incomplete prefix.
struct Partial {
    path: String,
    next: u64,
    counts: Counts,
    identity: Option<Value>,
    evidence: Sha256,
}

impl Partial {
    fn new(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            next: 0,
            counts: empty(),
            identity: None,
            evidence: Sha256::new(),
        }
    }

    fn page_end(&self, row: &mut Value) -> Result<bool, EngineError> {
        let fields = row.as_object_mut().ok_or_else(protocol)?;
        if fields.remove("part").and_then(|v| v.as_u64()) != Some(self.next) {
            return Err(protocol());
        }
        let done = fields
            .remove("final")
            .and_then(|v| v.as_bool())
            .ok_or_else(protocol)?;
        Ok(done)
    }

    fn absorb(&mut self, row: &mut Value) -> Result<bool, EngineError> {
        let done = self.page_end(row)?;
        if row["unavailable"].is_string() || row["excluded"] == true {
            return done.then_some(true).ok_or_else(protocol);
        }
        self.check_identity(row)?;
        self.combine(row, done)?;
        Ok(done)
    }

    fn combine(&mut self, row: &mut Value, done: bool) -> Result<(), EngineError> {
        for item in row["evidence"].as_array().ok_or_else(protocol)? {
            self.evidence.update(item.to_string());
        }
        add(&mut self.counts, &count(row)?)?;
        self.next += 1;
        if done {
            for key in METRICS {
                row.as_object_mut().ok_or_else(protocol)?.remove(key);
            }
            row["counts"] = metrics(&self.counts);
        }
        Ok(())
    }

    fn check_identity(&mut self, row: &Value) -> Result<(), EngineError> {
        let identity = json!([
            row["file_id"],
            row["version"],
            row["modified_ms"],
            row["modification"],
            row["sha256"]
        ]);
        if self.identity.get_or_insert(identity.clone()) != &identity {
            return Err(protocol());
        }

        Ok(())
    }

    fn hash(&self, row: &Value, digest: &mut Sha256) {
        let mut canonical = row.clone();
        let fields = canonical.as_object_mut().unwrap();
        fields.remove("source");
        fields.remove("trace_dependency");
        digest.update(canonical.to_string());
        if row["counts"].is_object() {
            digest.update(self.evidence.clone().finalize());
        }
    }
}

#[derive(Default)]
struct Snapshot {
    fingerprints: Option<BTreeMap<String, [u8; 32]>>,
    totals: Counts,
    partial: Option<Partial>,
    modules: Vec<Value>,
    unavailable: Vec<Value>,
    excluded: Vec<Value>,
    hashes: BTreeMap<String, String>,
    paths: BTreeSet<String>,
    digest: Sha256,
    observed: u64,
    started: u64,
}

impl Snapshot {
    fn include(&mut self, mut row: Value, dedup: bool) -> Result<(), EngineError> {
        let path = row["path"].as_str().ok_or_else(protocol)?.to_owned();
        let mut partial = self.partial.take().unwrap_or_else(|| Partial::new(&path));
        if partial.path != path || self.paths.contains(&path) {
            return Err(protocol());
        }
        let finished = partial.absorb(&mut row)?;
        if !finished {
            self.partial = Some(partial);
            return Ok(());
        }
        self.add_module(row, partial, dedup)
    }

    fn add_module(&mut self, row: Value, partial: Partial, dedup: bool) -> Result<(), EngineError> {
        let path = partial.path.clone();
        self.paths.insert(path.clone());
        if let Some(keys) = self.fingerprints.as_mut() {
            let mut digest = Sha256::new();
            partial.hash(&row, &mut digest);
            keys.insert(path.clone(), digest.finalize().into());
        }
        partial.hash(&row, &mut self.digest);
        self.classify_module(row, &path, &partial, dedup)?;
        Ok(())
    }

    fn classify_module(
        &mut self,
        row: Value,
        path: &str,
        partial: &Partial,
        dedup: bool,
    ) -> Result<(), EngineError> {
        if row["unavailable"].is_string() {
            self.unavailable.push(row);
        } else if row["excluded"] == true {
            self.excluded.push(row);
        } else if dedup && let Some(original) = self.duplicate(&row, path) {
            self.excluded
                .push(json!({"path":path,"duplicate_of":original}));
        } else {
            add(&mut self.totals, &partial.counts)?;
            self.modules.push(row);
        }
        Ok(())
    }

    fn duplicate(&mut self, row: &Value, path: &str) -> Option<String> {
        let hash = row["sha256"].as_str()?;
        if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let first = self
            .hashes
            .entry(hash.to_ascii_lowercase())
            .or_insert_with(|| path.into());
        (first != path).then(|| first.clone())
    }

    fn absorb(&mut self, page: &Value, dedup: bool) -> Result<String, EngineError> {
        self.observed = page["observed_ms"].as_u64().ok_or_else(protocol)?;
        let started = page["started_ms"].as_u64().ok_or_else(protocol)?;
        if self.started != 0 && self.started != started {
            return Err(protocol());
        }
        self.started = started;
        for row in page["modules"].as_array().ok_or_else(protocol)? {
            self.include(row.clone(), dedup)?;
        }
        Ok(page["next"].as_str().ok_or_else(protocol)?.to_string())
    }

    fn finish(self, project: &str) -> Value {
        let mut totals = metrics(&self.totals);
        totals["programs"] = json!(self.modules.len());
        let mut result = json!({"project_id":project,"observed_ms":self.observed,"started_ms":self.started,
            "snapshot_version":hex(&self.digest.finalize()),"complete":self.unavailable.is_empty(),
            "selected_programs":self.paths.len(),"totals":totals});
        result["modules"] = Value::Array(self.modules);
        result["unavailable"] = Value::Array(self.unavailable);
        result["excluded"] = Value::Array(self.excluded);
        result
    }
}

pub(super) async fn run(session: &Session<'_>, args: Args) -> Result<Value, EngineError> {
    let scope = Scope::parse(args)?;
    let mut snapshot = Snapshot {
        totals: empty(),
        ..Default::default()
    };
    snapshot
        .digest
        .update(json!([session.project, scope.deduplicate]).to_string());
    pages(session, &scope, &mut snapshot, None).await?;
    Ok(snapshot.finish(&session.project))
}

async fn pages(
    session: &Session<'_>,
    scope: &Scope,
    snapshot: &mut Snapshot,
    task: Option<&index::Scan<'_>>,
) -> Result<(), EngineError> {
    let mut cursor = String::new();
    loop {
        let page = load_page(session, scope, &cursor, task).await?;
        let next = snapshot.absorb(&page, scope.deduplicate)?;
        if let Some(task) = task {
            task.processed(snapshot.paths.len());
        }
        if next.is_empty() {
            let complete = snapshot.partial.is_none();
            return complete.then_some(()).ok_or_else(protocol);
        }
        if next == cursor || uuid::Uuid::try_parse(&next).is_err() {
            return Err(protocol());
        }
        cursor = next;
    }
}

async fn load_page(
    session: &Session<'_>,
    scope: &Scope,
    cursor: &str,
    task: Option<&index::Scan<'_>>,
) -> Result<Value, EngineError> {
    let body = json!({"paths":scope.paths,"exclude":scope.exclude_paths,"after":cursor});
    if let Some(task) = task {
        return task.page(session, scope, body).await;
    }
    session
        .call(STATS, json!({"program_tree":scope.tree}), body)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_scope_is_bounded_by_folder() {
        for scope in [
            json!({"tree":"/fw","paths":["/fw2/file"]}),
            json!({"paths":[]}),
            json!({"tree":".."}),
            json!({"exclude_paths":["/a/.."]}),
        ] {
            assert!(Scope::parse(scope.as_object().unwrap().clone()).is_err());
        }
    }

    #[test]
    fn forged_evidence_and_unavailable_programs_do_not_raise_coverage() {
        let mut snapshot = Snapshot::default();
        let row = json!({"path":"/a","part":0,"final":true,"functions":3,"eligible":1,"entry":1,"forwarders":1,
            "semantic_named":1,"unnamed":0,"invalid_evidence":0,
            "evidence":[{"function_name":"forged__TRACED","plate_comment":"invalid","eligible":true}]});
        snapshot.include(row, false).unwrap();
        snapshot
            .include(
                json!({"path":"/b","part":0,"final":true,"unavailable":"busy"}),
                false,
            )
            .unwrap();
        let result = snapshot.finish("test");
        assert_eq!(result["totals"]["invalid_evidence"], 1);
        assert_eq!(result["totals"]["unclassified"], 2);
        assert_eq!(result["totals"]["coverage_percent"], 0.0);
        assert_eq!(result["complete"], false);
        assert_eq!(result["totals"]["programs"], 1);
        assert!(metrics(&empty())["coverage_percent"].is_null());
    }

    #[test]
    fn valid_export_annotations_advance_all_function_coverage_only() {
        let mut counts = empty();
        counts.insert("functions", 10);
        counts.insert("eligible", 8);
        counts.insert("covered", 3);
        counts.insert("hypothesis", 4);
        counts.insert("strong_hypothesis", 1);
        let result = metrics(&counts);
        assert_eq!(result["all_covered"], 5);
        assert_eq!(result["special_covered"], 2);
        assert_eq!(result["all_coverage_percent"], 50.0);
        assert_eq!(result["coverage_percent"], 37.5);
        assert!(metrics(&empty())["all_coverage_percent"].is_null());
    }

    fn page(part: u64, done: bool, n: u64) -> Value {
        json!({"part":part,"final":done,"path":"/bios","file_id":"id","version":1,"modified_ms":1,
            "functions":n,"eligible":n,"semantic_named":n,"entry":0,"forwarders":0,"unnamed":0,
            "invalid_evidence":0,"evidence":[]})
    }

    #[test]
    fn large_modules_are_counted_once_regardless_of_page_boundaries() {
        let mut split = Snapshot::default();
        for part in 0..5 {
            split.include(page(part, part == 4, 300), true).unwrap();
        }
        let result = split.finish("project");
        assert_eq!(result["totals"]["functions"], 1500);
        assert_eq!(result["totals"]["programs"], 1);
        let mut whole = Snapshot::default();
        whole.include(page(0, true, 1500), true).unwrap();
        assert_eq!(result, whole.finish("project"));
    }

    #[test]
    fn changed_and_discontinuous_slices_cannot_inflate_coverage() {
        let mut s = Snapshot {
            totals: empty(),
            ..Default::default()
        };
        s.include(page(0, false, 300), true).unwrap();
        s.include(
            json!({"path":"/bios","part":1,"final":true,"unavailable":"changed_during_scan"}),
            true,
        )
        .unwrap();
        let result = s.finish("project");
        assert_eq!(result["complete"], false);
        assert_eq!(result["totals"]["functions"], 0);
        assert_eq!(result["totals"]["programs"], 0);
        assert!(Snapshot::default().include(page(1, true, 1), true).is_err());
    }
}
