use super::*;

// Keep usage independent from the idle scheduler. Closing a session drops
// its timer, but the project should retain its position in the browser.
#[derive(Clone, Default)]
pub(super) struct Recent(Arc<std::sync::Mutex<BTreeMap<String, i64>>>);

impl Recent {
    pub(super) fn used(&self, id: &str) {
        let mut times = self.0.lock().unwrap_or_else(|e| e.into_inner());
        times.insert(id.to_owned(), briareus_scheduler::now());
    }

    pub(super) fn remove(&self, id: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    fn annotate_known(&self, rows: &mut [Value]) -> Vec<(usize, Project)> {
        let times = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut missing = Vec::new();
        for (index, row) in rows.iter_mut().enumerate() {
            if let Some(time) = row["project_id"].as_str().and_then(|id| times.get(id)) {
                row["last_used_ms"] = json!(time);
            }
            if let (Some(name), Some(path)) = (row["name"].as_str(), row["path"].as_str()) {
                missing.push((
                    index,
                    Project {
                        name: name.into(),
                        path: path.into(),
                    },
                ));
            }
        }
        missing
    }

    async fn lookup(
        missing: Vec<(usize, Project)>,
        storage: ProjectStorage,
    ) -> Vec<(usize, Option<i64>, Option<String>)> {
        tokio::task::spawn_blocking(move || {
            missing
                .into_iter()
                .map(|(i, project)| {
                    (
                        i,
                        storage.last_open_ms(&project),
                        storage.repository_identity(&project),
                    )
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default()
    }

    pub(super) async fn annotate(&self, result: &mut Value, storage: Option<ProjectStorage>) {
        let Some(rows) = result["projects"].as_array_mut() else {
            return;
        };
        let missing = self.annotate_known(rows);
        let Some(storage) = storage.filter(|_| !missing.is_empty()) else {
            return;
        };
        for (index, time, identity) in Self::lookup(missing, storage).await {
            if rows[index]["last_used_ms"].is_null()
                && let Some(time) = time
            {
                rows[index]["last_used_ms"] = json!(time);
            }
            if let Some(identity) = identity {
                rows[index]["repository_identity"] = json!(identity);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn uses_project_properties_after_restart_and_excludes_unknown_projects() {
        let root = tempfile::tempdir().unwrap();
        let storage = ProjectStorage::new(root.path()).unwrap();
        let project = storage.destination("fixture", "").unwrap();
        std::fs::write(&project.path, "").unwrap();
        let repo = root.path().join("fixture.rep");
        std::fs::create_dir(&repo).unwrap();
        std::fs::write(repo.join("project.prp"), "").unwrap();
        let mut result =
            json!({"projects":[project, {"project_id":"active"}, {"project_id":"unknown"}]});
        let recent = Recent::default();
        recent.used("active");
        recent.annotate(&mut result, Some(storage)).await;
        assert!(result["projects"][0]["last_used_ms"].is_number());
        assert!(result["projects"][1]["last_used_ms"].is_number());
        assert!(result["projects"][2]["last_used_ms"].is_null());
    }
}
