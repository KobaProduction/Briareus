//! Recent counter transitions from statistics already read by this panel node.
use super::analysis_statistics::COUNT_FIELDS;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};

const DAY: u64 = 86_400_000;
const LIMIT: usize = 16_384;
type Key = [u8; 32];
type Counts = [u64; COUNT_FIELDS.len()];

#[derive(Default)]
pub(crate) struct History {
    last: HashMap<Key, (u64, Counts)>,
    events: VecDeque<Transition>,
}

struct Transition {
    key: Key,
    at: u64,
    before: Counts,
    after: Counts,
}

fn identity(project: &str, row: &Value) -> Option<Key> {
    let path = row["path"].as_str()?;
    let id = row["file_id"].as_str()?;
    if id.is_empty() || path.is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    for field in [project, path, id] {
        hash.update(field.len().to_le_bytes());
        hash.update(field.as_bytes());
    }
    Some(hash.finalize().into())
}

impl Transition {
    fn render(&self, path: &str) -> Value {
        let changes: Vec<_> = COUNT_FIELDS
            .iter()
            .zip(self.before)
            .zip(self.after)
            .filter(|((_, prev), next)| prev != next)
            .map(|((field, before), after)| json!({"field":field,"before":before,"after":after}))
            .collect();
        json!({"path":path, "observed_ms":self.at, "changes":changes})
    }
}

impl History {
    fn observe(&mut self, key: Key, at: u64, counts: Counts) {
        if let Some(&(time, before)) = self.last.get(&key) {
            if time >= at {
                return;
            }
            if before != counts && at - time <= DAY {
                self.events.push_front(Transition {
                    key,
                    at,
                    before,
                    after: counts,
                });
                self.events.truncate(2048);
            }
        }
        self.last.insert(key, (at, counts));
    }

    fn trim(&mut self, since: u64) {
        self.events.retain(|entry| entry.at >= since);
        if self.last.len() > LIMIT {
            // A whole project scan shares a timestamp. Break ties by identity so
            // a single large scan cannot evict its entire comparison baseline.
            let mut order: Vec<_> = self
                .last
                .iter()
                .map(|(key, (time, _))| (*time, *key))
                .collect();
            let index = order.len() - LIMIT * 3 / 4;
            let threshold = *order.select_nth_unstable(index).1;
            self.last
                .retain(|key, (time, _)| (*time, *key) >= threshold);
        }
    }

    fn observe_modules<'a>(
        &mut self,
        project: &str,
        modules: &'a [Value],
        at: u64,
    ) -> HashMap<Key, &'a str> {
        let mut selected = HashMap::new();
        for row in modules {
            let Some(key) = identity(project, row) else {
                continue;
            };
            selected.insert(key, row["path"].as_str().unwrap_or_default());
            // Only validated rows participate. Missing modules are never zeroed.
            let counts =
                COUNT_FIELDS.map(|field| row["counts"][field].as_u64().unwrap_or_default());
            self.observe(key, at, counts);
        }
        selected
    }

    pub(super) fn record(&mut self, project: &str, snapshot: &Value) -> Value {
        let Some(modules) = snapshot["modules"].as_array() else {
            return json!([]);
        };
        let at = snapshot["observed_ms"].as_u64().unwrap_or_default();
        let since = at.saturating_sub(DAY);
        let selected = self.observe_modules(project, modules, at);
        self.trim(since);
        self.matching_events(&selected, at, since)
    }

    fn matching_events(&self, selected: &HashMap<Key, &str>, at: u64, since: u64) -> Value {
        let mut matching: Vec<_> = self
            .events
            .iter()
            .filter_map(|event| Some((event, *selected.get(&event.key)?)))
            .filter(|(event, _)| event.at <= at && event.at >= since)
            .collect();
        matching.sort_by_key(|(event, _)| std::cmp::Reverse(event.at));
        Value::Array(
            matching
                .into_iter()
                .take(100)
                .map(|(event, path)| event.render(path))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_scans_keep_a_bounded_baseline_at_the_same_timestamp() {
        let mut history = History::default();
        for index in 0..=LIMIT {
            let key = Sha256::digest(index.to_le_bytes()).into();
            history.observe(key, 123, [0; COUNT_FIELDS.len()]);
        }
        history.trim(0);
        assert_eq!(history.last.len(), LIMIT * 3 / 4);
    }

    fn assert_changes(result: &Value) {
        assert_eq!(
            result[0]["changes"],
            json!([
                {"field":"hypothesis","before":2,"after":1},
                {"field":"traced","before":1,"after":2}
            ])
        );
    }

    fn assert_file_isolation(history: &mut History, project: &str, snapshot: &Value) {
        let empty = json!([]);
        let mut different = snapshot.clone();
        different["modules"][0]["file_id"] = json!("new");
        assert_eq!(history.record(project, &different), empty);
        different["modules"] = json!([]);
        assert_eq!(history.record(project, &different), empty);
    }

    fn fixture_snapshot() -> Value {
        serde_json::from_str(include_str!("../acceptance/statistics.json")).unwrap()
    }

    #[test]
    fn history_compares_observations_by_project_path_and_file_identity() {
        let mut history = History::default();
        let mut snapshot = fixture_snapshot();
        let project = "original";
        let time = snapshot["observed_ms"].as_u64().unwrap();
        let empty = json!([]);
        assert_eq!(history.record(project, &snapshot), empty);
        let old = snapshot.clone();
        snapshot["observed_ms"] = json!(time + 1);
        snapshot["modules"][0]["counts"]["hypothesis"] = json!(1);
        snapshot["modules"][0]["counts"]["traced"] = json!(2);
        let result = history.record(project, &snapshot);
        assert_changes(&result);
        assert_eq!(history.record("other", &snapshot), empty);
        assert_eq!(history.record(project, &old), empty);
        assert_eq!(history.record(project, &snapshot), result);
        assert_file_isolation(&mut history, project, &snapshot);
        snapshot["observed_ms"] = json!(time + DAY + 2);
        assert_eq!(history.record(project, &snapshot), empty);
    }
}
