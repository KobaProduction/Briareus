//! Connector for the project owner's single-use cursor. No pair scheduling,
//! receipt expansion, target opens or mutation retries in the Hand.
use super::*;

pub(super) const ROUTE: &str = "/run_firmware_relations";

async fn call(
    lease: &mut ProjectLease<'_>,
    scope: &str,
    data: Value,
) -> Result<Value, EngineError> {
    let args = Arguments::from_iter([
        ("scope_sha256".into(), json!(scope)),
        ("request_json".into(), json!(data.to_string())),
    ]);
    let result = request(
        lease,
        crate::dispatch::NativeRequest::scoped(
            Method::POST,
            ROUTE,
            &[],
            Some(args),
            Duration::from_secs(600),
        ),
    )
    .await?;
    if result["success"] != true || result["scope_sha256"] != scope {
        return Err(EngineError::InvalidResponse);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(scope: &str, source: usize, size: usize) -> Receipt {
        Receipt {
            source,
            edges: (0..size)
                .filter(|&i| i != source)
                .map(|i| (i, 0, 0))
                .collect(),
            relation_count: (size - 1) as u32,
            dispatch_relation_count: 0,
            interface_candidate_count: 0,
            relation_sha256: "b".repeat(64),
            workers: 1,
            batches: 1,
            scope_sha256: scope.into(),
            verified: true,
            resolved_calls: 0,
        }
    }

    #[test]
    fn full_dense_scope_fits_even_the_regular_checkpoint_budget() {
        let size = MAX_PROGRAMS;
        let scope = "a".repeat(64);
        let mut bytes = 0;
        let mut progress = Progress::default();
        for i in 0..size {
            let proof = row(&scope, i, size);
            let event = proof.event();
            bytes += event.to_string().len() + 1;
            Receipt::parse(event, size, &scope, i.checked_sub(1))
                .unwrap()
                .account(&mut progress);
        }
        assert_eq!(progress.guid_candidate_pairs, size * (size - 1));
        assert_eq!(
            progress.guid_candidate_relations,
            (size * (size - 1)) as u64
        );
        assert!(bytes < 6 * 1024 * 1024);
    }

    #[test]
    fn source_proofs_reject_duplicate_edges_replays_wrong_scope_and_missing_services() {
        let scope = "c".repeat(64);
        let paths = ["/a".to_owned(), "/b".to_owned(), "/c".to_owned()];
        let mut session = Session {
            paths: paths.iter().collect(),
            scope: &scope,
            remaining: 4,
            services: vec![true; 3],
            previous: None,
        };
        let mut progress = Progress::default();
        let event = row(&scope, 0, 3).event();
        for (k, v) in [
            ("verified", json!(false)),
            ("edges", json!([[1, 0, 0], [1, 0, 0]])),
            ("edges", json!([[0, 1, 1]])),
            ("scope_sha256", json!("d".repeat(64))),
            ("edges", json!([[1, 0, -1]])),
            ("edges", json!([[3, 0, 1]])),
        ] {
            let mut bad = event.clone();
            bad[k] = v;
            assert!(session.accept(bad, &mut progress).is_err());
        }
        session.accept(event.clone(), &mut progress).unwrap();
        assert!(session.accept(event, &mut progress).is_err());
        assert_eq!(progress.guid_candidate_pairs, 2);
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct Receipt {
    pub source: usize,
    pub edges: Vec<(usize, u32, i32)>,
    pub relation_count: u32,
    pub dispatch_relation_count: u32,
    pub interface_candidate_count: u32,
    pub relation_sha256: String,
    pub workers: u32,
    pub batches: u32,
    pub scope_sha256: String,
    pub verified: bool,
    pub resolved_calls: u32,
}

impl Receipt {
    pub fn parse(
        value: Value,
        size: usize,
        scope: &str,
        previous: Option<usize>,
    ) -> Result<Self, EngineError> {
        let r: Self = serde_json::from_value(value).map_err(|_| EngineError::InvalidResponse)?;
        if !r.verified
            || r.scope_sha256 != scope
            || r.resolved_calls != 0
            || !digest(&json!(r.relation_sha256))
            || r.source >= size
            || previous.is_some_and(|p| r.source <= p)
            || r.edges.is_empty()
            || !(1..=r.edges.len()).contains(&(r.workers as usize))
            || !(1..=r.edges.len()).contains(&(r.batches as usize))
            || r.edges.windows(2).any(|w| w[0].0 >= w[1].0)
            || r.edges
                .iter()
                .any(|&(i, _, d)| i >= size || i == r.source || d < -1)
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok(r)
    }

    pub(super) fn account(&self, progress: &mut Progress) {
        progress.guid_candidate_pairs += self.edges.len();
        progress.link_batches += self.batches as usize;
        progress.link_workers_peak = progress.link_workers_peak.max(self.workers.into());
        progress.guid_candidate_relations += u64::from(self.relation_count);
        progress.dispatch_relations += u64::from(self.dispatch_relation_count);
        progress.interface_method_candidates += u64::from(self.interface_candidate_count);
        for &(_, imports, services) in &self.edges {
            progress.native_import_bindings += u64::from(imports);
            progress.static_service_dependencies += services.max(0) as u64;
        }
    }

    fn event(&self) -> Value {
        let mut event = json!(self);
        event["event"] = json!("firmware_source_verified");
        event
    }
}

fn cursor(result: &Value) -> Result<Option<Uuid>, EngineError> {
    result
        .get("cursor")
        .map(|v| serde_json::from_value(v.clone()).map_err(|_| EngineError::InvalidResponse))
        .transpose()
}

struct Session<'a> {
    paths: Vec<&'a String>,
    scope: &'a str,
    services: Vec<bool>,
    remaining: usize,
    previous: Option<usize>,
}

impl Session<'_> {
    fn accept(&mut self, value: Value, progress: &mut Progress) -> Result<Value, EngineError> {
        let row = Receipt::parse(value, self.paths.len(), self.scope, self.previous)?;
        for &(i, _, d) in &row.edges {
            if (d >= 0) != (self.services[i] && self.services[row.source]) {
                return Err(EngineError::InvalidResponse);
            }
        }
        self.remaining = self
            .remaining
            .checked_sub(row.edges.len())
            .ok_or(EngineError::InvalidResponse)?;
        self.previous = Some(row.source);
        progress.current_program = Some(self.paths[row.source].clone());
        row.account(progress);
        Ok(row.event())
    }

    async fn drain(
        &mut self,
        lease: &mut ProjectLease<'_>,
        mut next: Option<Uuid>,
        cancel: &watch::Receiver<bool>,
        progress: &mut Progress,
        checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
    ) -> Result<bool, EngineError> {
        while let Some(token) = next {
            if *cancel.borrow() {
                call(lease, self.scope, json!({"cursor":token,"cancel":true})).await?;
                return Ok(false);
            }
            if self.remaining == 0 {
                return Err(EngineError::InvalidResponse);
            }
            let result = call(lease, self.scope, json!({"cursor":token})).await?;
            next = cursor(&result)?;
            let event = self.accept(result, progress)?;
            checkpoint(progress, event)?;
        }
        if self.remaining != 0 {
            return Err(EngineError::InvalidResponse);
        }
        Ok(true)
    }
}

fn check_plan(result: &Value, size: usize) -> Result<usize, EngineError> {
    let count = result["pairs"]
        .as_u64()
        .ok_or(EngineError::InvalidResponse)?;
    if result["programs"] != size
        || count > (size * size.saturating_sub(1)) as u64
        || !result["dispatch_complete"].is_boolean()
        || !result["complete"].is_boolean()
        || !result["observations"].is_u64()
        || cursor(result)?.is_some() != (count > 0)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(count as usize)
}

pub(super) async fn run(
    lease: &mut ProjectLease<'_>,
    options: &LinkOptions<'_>,
    digests: &BTreeMap<String, String>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let mut paths = options.paths.iter().collect::<Vec<_>>();
    paths.sort_unstable();
    let services = paths.iter().map(|p| digests.contains_key(*p)).collect();
    let programs = paths
        .iter()
        .map(|p| json!({"path":p,"service_sha256":digests.get(*p)}))
        .collect::<Vec<_>>();
    let data = json!({"programs":programs,"services":options.services(),"refresh":options.refresh});
    let result = call(lease, options.scope, data).await?;
    let remaining = check_plan(&result, paths.len())?;
    progress.dispatch_incomplete |= result["dispatch_complete"] == false;
    if result["complete"] == false {
        checkpoint(
            progress,
            json!({"event":"guid_inventory_incomplete","scope_sha256":options.scope}),
        )?;
        return Ok(false);
    }
    progress.stage = "guid_candidate_links".into();
    checkpoint(
        progress,
        json!({"event":"guid_candidate_plan","scope_sha256":options.scope,
        "observations":result["observations"],"pairs":remaining,"cached":result["cached"],
        "kind":"candidate_guid_match","receipts":"native_source_v1"}),
    )?;
    let mut session = Session {
        paths,
        scope: options.scope,
        remaining,
        services,
        previous: None,
    };
    session
        .drain(
            lease,
            cursor(&result)?,
            options.cancel,
            progress,
            checkpoint,
        )
        .await
}
