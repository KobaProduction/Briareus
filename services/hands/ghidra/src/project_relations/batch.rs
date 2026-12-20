//! A single project lease remains the only writer. Native workers inspect
//! saved targets in parallel. Never retry a rejected or uncertain mutation.
use super::*;

const BATCH_ROUTE: &str = "/batch_firmware_relations";
const MAX_TARGETS: usize = 32;

pub(crate) fn available(schema: &NativeSchema) -> bool {
    matches_contracts(
        schema,
        &[(
            BATCH_ROUTE,
            "POST",
            &[
                ("program", "string", "query"),
                ("scope_sha256", "string", "body"),
                ("plan_json", "string", "body"),
                ("verify_only", "boolean", "body"),
            ],
        )],
    )
}

fn plan_json(pairs: &[PairIdentity], ctx: &PairContext<'_>) -> Result<String, EngineError> {
    let source = &pairs[0].source;
    let targets: Vec<_> = pairs
        .iter()
        .map(|pair| {
            let hash = should_link_services(pair, ctx).then(|| &ctx.service_digests[&pair.target]);
            json!({"identity": ctx.identities[&pair.target], "service_sha256":hash})
        })
        .collect();
    let plan = json!({"source":ctx.identities[source],
        "service_sha256":ctx.service_digests.get(source).filter(|_|ctx.services),
        "targets":targets})
    .to_string();
    if plan.len() > 262144 {
        return Err(EngineError::Invalid(
            "Relation batch exceeds native input bound",
        ));
    }
    Ok(plan)
}

async fn call(
    lease: &mut ProjectLease<'_>,
    source: &str,
    scope: &str,
    plan: &str,
    verify: bool,
) -> Result<Value, EngineError> {
    let body = Arguments::from_iter([
        ("scope_sha256".into(), json!(scope)),
        ("plan_json".into(), json!(plan)),
        ("verify_only".into(), json!(verify)),
    ]);
    request(
        lease,
        crate::dispatch::NativeRequest::scoped(
            Method::POST,
            BATCH_ROUTE,
            &[("program", source)],
            Some(body),
            Duration::from_secs(120),
        ),
    )
    .await
}

fn rows(result: &Value, size: usize, verify: bool) -> Result<&[Value], EngineError> {
    if result["success"] != true || result["verify_only"] != verify {
        return Err(EngineError::InvalidResponse);
    }
    result["pairs"]
        .as_array()
        .filter(|v| v.len() == size)
        .map(Vec::as_slice)
        .ok_or(EngineError::InvalidResponse)
}

fn validate(
    row: &Value,
    pair: &PairIdentity,
    ctx: &PairContext<'_>,
) -> Result<PairResults, EngineError> {
    let counts = validate_guid_result(&row["guid"], &pair.source, &pair.target, ctx)?;
    let service = row.get("service");
    if service.is_some() != should_link_services(pair, ctx)
        || service.is_some_and(|s| !valid_service_link(s, pair, ctx))
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(PairResults {
        guid: row["guid"].clone(),
        service: service.cloned(),
        counts,
    })
}

fn verify(
    row: &Value,
    pair: &PairIdentity,
    ctx: &PairContext<'_>,
    result: &PairResults,
) -> Result<(), EngineError> {
    verified_guid_readback(&row["guid"], &result.guid, pair, ctx, result.counts)?;
    match (&result.service, row.get("service")) {
        (Some(s), Some(current)) => verified_service_readback(current, s, pair, ctx),
        (None, None) => Ok(()),
        _ => Err(EngineError::InvalidResponse),
    }
}

fn receipts(
    pairs: &[PairIdentity],
    results: &[PairResults],
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let mut events = Vec::new();
    let mut collect = |_: &Progress, event| {
        events.push(event);
        Ok(())
    };
    let mut within_limit = true;
    for (pair, result) in pairs.iter().zip(results) {
        if let Some(service) = &result.service {
            record_service(service, pair, progress, &mut collect)?;
        }
        within_limit &=
            record_guid_pair(result.counts, &result.guid, pair, progress, &mut collect)?;
    }
    // One durability barrier. The public journal still contains one NDJSON
    // line per proof and keeps the original deterministic dependency order.
    checkpoint(progress, Value::Array(events))?;
    Ok(within_limit)
}

async fn group(
    lease: &mut ProjectLease<'_>,
    pairs: &[PairIdentity],
    ctx: &PairContext<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let source = &pairs[0].source;
    let plan = plan_json(pairs, ctx)?;
    progress.current_program = Some(source.clone());
    let name = open(lease, source).await?;
    let write = call(lease, source, ctx.scope, &plan, false).await?;
    let workers = write["workers"]
        .as_u64()
        .filter(|n| (1..=pairs.len() as u64).contains(n))
        .ok_or(EngineError::InvalidResponse)?;
    let mut results = Vec::with_capacity(pairs.len());
    let mut changed = false;
    for (row, pair) in rows(&write, pairs.len(), false)?.iter().zip(pairs) {
        let result = validate(row, pair, ctx)?;
        changed |= pair_changed(&result)?;
        results.push(result);
    }
    if changed {
        save_close(lease, source, &name).await?;
    } else {
        close(lease, source).await?;
    }
    if open(lease, source).await? != name {
        return Err(EngineError::InvalidResponse);
    }
    let read = call(lease, source, ctx.scope, &plan, true).await?;
    for ((row, pair), result) in rows(&read, pairs.len(), true)?
        .iter()
        .zip(pairs)
        .zip(&results)
    {
        verify(row, pair, ctx, result)?;
    }
    close(lease, source).await?;
    progress.link_batches += 1;
    progress.link_workers_peak = progress.link_workers_peak.max(workers);
    receipts(pairs, &results, progress, checkpoint)
}

pub(super) async fn run(
    lease: &mut ProjectLease<'_>,
    plan: &RelationPlan,
    ctx: &PairContext<'_>,
    cancel: &watch::Receiver<bool>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let mut iter = plan.pairs.pairs().peekable();
    while let Some(&(source, _)) = iter.peek() {
        if *cancel.borrow() {
            return Ok(false);
        }
        let mut group_pairs = Vec::new();
        while group_pairs.len() < MAX_TARGETS && iter.peek().is_some_and(|(a, _)| *a == source) {
            let (a, b) = iter.next().ok_or(EngineError::InvalidResponse)?;
            group_pairs.push(relation_pair(plan, a, b));
        }
        if !group(lease, &group_pairs, ctx, progress, checkpoint).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_requires_exact_contract_and_ordered_complete_receipts() {
        let mut schema: NativeSchema = serde_json::from_value(json!({"tools":[{
        "path":BATCH_ROUTE,"method":"POST","params":[
            {"name":"program","type":"string","source":"query"},
            {"name":"scope_sha256","type":"string","source":"body"},
            {"name":"plan_json","type":"string","source":"body"},
            {"name":"verify_only","type":"boolean","source":"body"}
        ]}]}))
        .unwrap();
        assert!(available(&schema));
        schema.tools[0].params.pop();
        assert!(!available(&schema));
        schema.tools.clear();
        assert!(!available(&schema));
        let data = json!({"success":true,"verify_only":true,"pairs":[{}]});
        assert!(rows(&data, 2, true).is_err());
        assert!(rows(&data, 1, false).is_err());
        let source = json!({"path":"/left"});
        let target = json!({"path":"/right"});
        let pair = PairIdentity {
            source: "/left".to_owned(),
            target: "/right".to_owned(),
        };
        let ids = BTreeMap::from([
            (pair.source.clone(), source.clone()),
            (pair.target.clone(), target.clone()),
        ]);
        let ctx = PairContext {
            scope: "scope",
            services: false,
            identities: &ids,
            service_digests: &BTreeMap::new(),
        };
        let guid = json!({"success":true,"changed":true,"dry_run":false,"scope_sha256":"scope",
            "kind":"candidate_guid_match","resolved_calls":0,"source_identity":source,
            "target_identity":target,"relation_count":1,"relation_sha256":"a".repeat(64)});
        let mut row = json!({"guid":guid});
        let result = validate(&row, &pair, &ctx).unwrap();
        row["guid"]["target_identity"] = source;
        assert!(validate(&row, &pair, &ctx).is_err());
        row["guid"]["target_path"] = json!("/right");
        verify(&row, &pair, &ctx, &result).unwrap();
        row["guid"]["relation_sha256"] = json!("b".repeat(64));
        assert!(verify(&row, &pair, &ctx, &result).is_err());
        row["guid"] = guid;
        row["service"] = json!({});
        assert!(validate(&row, &pair, &ctx).is_err());
    }
}
