//! An immutable manifest is split once on the provider. Each cursor has
//! independent, sequential page and evidence validation. The final projection
//! sorts by path, so lane scheduling cannot affect duplicate selection.
use super::*;
use crate::engine::Engine;

struct Reader {
    engine: Engine,
    project: String,
}

impl Reader {
    async fn request(
        &self,
        scan: &Scan<'_>,
        paths: &BTreeSet<String>,
        cursor: &str,
    ) -> Result<Option<Value>, EngineError> {
        let body = Args::from_iter([
            ("project_path".into(), json!(self.project)),
            ("paths".into(), json!(paths)),
            ("after".into(), json!(cursor)),
        ]);
        if !scan.active("running", None) {
            return Err(protocol());
        }
        let result = self.engine.closed_statistics(&body).await?;
        if scan.index.generation(scan.id).as_deref() != Some(scan.generation) {
            return Err(protocol());
        }
        Ok(result)
    }

    async fn next_page(&self, scan: &Scan<'_>, cursor: &str) -> Result<Value, EngineError> {
        uuid::Uuid::try_parse(cursor).map_err(|_| protocol())?;
        self.request(scan, &BTreeSet::new(), cursor)
            .await?
            .ok_or_else(protocol)
    }

    async fn lane(
        &self,
        scan: &Scan<'_>,
        mut cursor: String,
        started: u64,
    ) -> Result<Snapshot, EngineError> {
        let mut snapshot = Snapshot {
            fingerprints: Some(BTreeMap::new()),
            totals: empty(),
            started,
            ..Default::default()
        };
        loop {
            let page = self.next_page(scan, &cursor).await?;
            let next = snapshot.absorb(&page, false)?;
            scan.processed(&page);
            if next.is_empty() {
                return finish_lane(snapshot);
            }
            if next == cursor {
                return Err(protocol());
            }
            cursor = next;
        }
    }

    async fn collect(&self, scan: &Scan<'_>, manifest: &Value) -> Result<Snapshot, EngineError> {
        let started = manifest["started_ms"].as_u64().ok_or_else(protocol)?;
        let lanes: Vec<String> =
            serde_json::from_value(manifest["cursors"].clone()).map_err(|_| protocol())?;
        let snapshot = match lanes.as_slice() {
            [one] => self.lane(scan, one.clone(), started).await?,
            [one, two] if one != two => {
                let (left, right) = tokio::try_join!(
                    self.lane(scan, one.clone(), started),
                    self.lane(scan, two.clone(), started),
                )?;
                merge(left, right)?
            }
            _ => return Err(protocol()),
        };
        if manifest["total"].as_u64() != Some(snapshot.paths.len() as u64) {
            return Err(protocol());
        }
        Ok(snapshot)
    }
}

fn finish_lane(snapshot: Snapshot) -> Result<Snapshot, EngineError> {
    snapshot
        .partial
        .is_none()
        .then_some(snapshot)
        .ok_or_else(protocol)
}

fn merge(mut left: Snapshot, mut right: Snapshot) -> Result<Snapshot, EngineError> {
    if !left.paths.is_disjoint(&right.paths) || left.started != right.started {
        return Err(protocol());
    }
    left.observed = left.observed.max(right.observed);
    left.paths.append(&mut right.paths);
    left.modules.append(&mut right.modules);
    left.unavailable.append(&mut right.unavailable);
    left.fingerprints
        .as_mut()
        .ok_or_else(protocol)?
        .append(right.fingerprints.as_mut().ok_or_else(protocol)?);
    Ok(left)
}

impl Scan<'_> {
    pub(super) async fn closed(
        &self,
        paths: &BTreeSet<String>,
    ) -> Result<Option<Snapshot>, EngineError> {
        let (engine, project) = self
            .index
            .hand
            .projects
            .statistics_reader(self.id, self.generation)
            .await?;
        let reader = Reader { engine, project };
        let Some(manifest) = reader.request(self, paths, "").await? else {
            return Ok(None);
        };
        self.processed(&manifest);
        reader.collect(self, &manifest).await.map(Some)
    }
}
