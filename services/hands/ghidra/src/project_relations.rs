//! Candidate GUID relations are native Program property maps, not call edges.
//! Index complete scope evidence before writing anything. At most two open
//! programs are owned at any point, with exact path and saved readback.
use std::{collections::BTreeMap, time::Duration};

use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::{
    engine::{Arguments, EngineError, NativeSchema},
    project_analysis::{MAX_PROGRAMS, Progress, close, get, open, request, save_close},
    projects::ProjectLease,
};

const MAX_OBSERVATIONS: usize = 65_536;
const WORDS: usize = MAX_PROGRAMS.div_ceil(64);
const MAX_EDGES: u64 = 65_536;

// A compact directed adjacency matrix over the bounded project inventory.
// A dense 512-program graph uses 32 KiB instead of cloning 261,632 path pairs.
// GUID groups are unioned wordwise; identical observations cannot multiply work.
type ProgramBits = [u64; WORDS];
fn mark(bits: &mut ProgramBits, index: usize) {
    bits[index / 64] |= 1u64 << (index % 64);
}
fn contains(bits: &ProgramBits, index: usize) -> bool {
    bits[index / 64] & (1u64 << (index % 64)) != 0
}
struct PairPlan(Vec<ProgramBits>);
impl PairPlan {
    fn new(count: usize) -> Result<Self, EngineError> {
        if count > MAX_PROGRAMS {
            return Err(EngineError::Invalid("relation scope exceeds program bound"));
        }
        Ok(Self(vec![[0; WORDS]; count]))
    }
    fn insert(&mut self, source: usize, target: usize) {
        if source != target {
            mark(&mut self.0[source], target);
        }
    }
    fn add_group(&mut self, group: &ProgramBits) {
        for (source, row) in self.0.iter_mut().enumerate() {
            if contains(group, source) {
                for (word, members) in row.iter_mut().zip(group) {
                    *word |= members;
                }
                row[source / 64] &= !(1u64 << (source % 64));
            }
        }
    }
    fn len(&self) -> usize {
        self.0
            .iter()
            .flatten()
            .map(|word| word.count_ones() as usize)
            .sum()
    }
    fn pairs(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.0.iter().enumerate().flat_map(|(source, row)| {
            (0..self.0.len())
                .filter(move |&target| contains(row, target))
                .map(move |target| (source, target))
        })
    }
}

type Parameter = (&'static str, &'static str, &'static str);
type Contract = (&'static str, &'static str, &'static [Parameter]);

pub(crate) fn available(schema: &NativeSchema) -> bool {
    let contracts: &[Contract] = &[
        (
            "/collect_firmware_guid_evidence",
            "GET",
            &[
                ("program", "string", "query"),
                ("scope_sha256", "string", "query"),
            ],
        ),
        (
            "/link_firmware_guid_candidates",
            "POST",
            &[
                ("program", "string", "query"),
                ("target_program", "string", "query"),
                ("scope_sha256", "string", "body"),
                ("dry_run", "boolean", "body"),
            ],
        ),
        (
            "/get_firmware_guid_relations",
            "GET",
            &[
                ("program", "string", "query"),
                ("target_path", "string", "query"),
                ("scope_sha256", "string", "query"),
            ],
        ),
    ];
    matches_contracts(schema, contracts)
}

pub(crate) fn services_available(schema: &NativeSchema) -> bool {
    available(schema)
        && matches_contracts(
            schema,
            &[
                (
                    "/analyze_firmware_services",
                    "POST",
                    &[
                        ("program", "string", "query"),
                        ("scope_sha256", "string", "body"),
                        ("dry_run", "boolean", "body"),
                    ],
                ),
                (
                    "/get_firmware_service_evidence",
                    "GET",
                    &[
                        ("program", "string", "query"),
                        ("scope_sha256", "string", "query"),
                        ("evidence_sha256", "string", "query"),
                    ],
                ),
                (
                    "/link_firmware_service_dependencies",
                    "POST",
                    &[
                        ("program", "string", "query"),
                        ("target_program", "string", "query"),
                        ("scope_sha256", "string", "body"),
                        ("source_evidence_sha256", "string", "body"),
                        ("target_evidence_sha256", "string", "body"),
                        ("dry_run", "boolean", "body"),
                    ],
                ),
                (
                    "/get_firmware_service_dependencies",
                    "GET",
                    &[
                        ("program", "string", "query"),
                        ("target_path", "string", "query"),
                        ("scope_sha256", "string", "query"),
                    ],
                ),
            ],
        )
}

fn matches_contracts(schema: &NativeSchema, contracts: &[Contract]) -> bool {
    contracts.iter().all(|(path, method, params)| {
        let found: Vec<_> = schema.tools.iter().filter(|t| t.path == *path).collect();
        matches!(found.as_slice(), [t] if t.method==*method && t.params.len()==params.len()
            && params.iter().all(|(name,kind,source)|t.params.iter().any(|p|
                p.name==*name && p.kind==*kind && p.source==*source)))
    })
}

fn digest(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn identity(value: &Value, path: &str) -> bool {
    value["path"] == path
        && digest(&value["source_sha256"])
        && [
            "domain_file_id",
            "language",
            "image_base",
            "image_base_space",
        ]
        .iter()
        .all(|k| {
            value[k]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 1024)
        })
}

async fn exact_handles(lease: &mut ProjectLease<'_>, paths: &[&str]) -> Result<(), EngineError> {
    let value = get(lease, "/list_open_programs", &[]).await?;
    let rows = value["programs"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if rows.len() != paths.len()
        || paths.iter().any(|p| {
            rows.iter()
                .filter(|r| r["path"].as_str() == Some(p))
                .count()
                != 1
        })
    {
        return Err(EngineError::Rejected(
            "Native relation program handles not verified".into(),
        ));
    }
    Ok(())
}

async fn open_target(
    lease: &mut ProjectLease<'_>,
    source: &str,
    target: &str,
) -> Result<(), EngineError> {
    let value = get(
        lease,
        "/open_program",
        &[("path", target), ("auto_analyze", "false")],
    )
    .await?;
    if value["success"] != true || value["path"] != target {
        return Err(EngineError::InvalidResponse);
    }
    exact_handles(lease, &[source, target]).await
}

async fn close_target(
    lease: &mut ProjectLease<'_>,
    source: &str,
    target: &str,
) -> Result<(), EngineError> {
    let value = request(
        lease,
        Method::POST,
        "/close_program",
        &[],
        Some(Arguments::from_iter([
            ("name".into(), json!(target)),
            ("save".into(), json!(true)),
        ])),
        Duration::from_secs(60),
    )
    .await?;
    if value["closed_count"] != 1 {
        return Err(EngineError::InvalidResponse);
    }
    exact_handles(lease, &[source]).await
}

async fn collect_services(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    scope: &str,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<String>, EngineError> {
    progress.stage = "firmware_service_evidence".into();
    let result = request(
        lease,
        Method::POST,
        "/analyze_firmware_services",
        &[("program", path)],
        Some(Arguments::from_iter([
            ("scope_sha256".into(), json!(scope)),
            ("dry_run".into(), json!(false)),
        ])),
        Duration::from_secs(60),
    )
    .await?;
    if result["success"] != true
        || result["dry_run"] != false
        || result["scope_sha256"] != scope
        || result["kind"] != "typed_static_service_call"
        || !identity(&result["program_identity"], path)
    {
        return Err(EngineError::InvalidResponse);
    }
    // Optional on older compatible engines. These counts describe the
    // bounded scan, not completeness of runtime interface recovery.
    let diagnostics = match result.get("diagnostics") {
        None => json!({}),
        Some(value) => {
            let entries = value.as_object().ok_or(EngineError::InvalidResponse)?;
            if entries.len() > 64
                || entries.iter().any(|(key, count)| {
                    key.is_empty()
                        || key.len() > 128
                        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        || count.as_u64().is_none_or(|n| n > 250_000)
                })
            {
                return Err(EngineError::InvalidResponse);
            }
            value.clone()
        }
    };
    if result["complete"] != true || result["persisted"] != true {
        checkpoint(
            progress,
            json!({"event":"service_evidence_incomplete","path":path,
            "bounded":result["bounded"],"decompile_failures":result["decompile_failures"],
            "diagnostics":diagnostics}),
        )?;
        return Ok(None);
    }
    let count = result["observation_count"]
        .as_u64()
        .filter(|n| *n <= 2048)
        .ok_or(EngineError::InvalidResponse)?;
    if !digest(&result["evidence_sha256"]) {
        return Err(EngineError::InvalidResponse);
    }
    let hash = result["evidence_sha256"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?;
    if result["changed"]
        .as_bool()
        .ok_or(EngineError::InvalidResponse)?
    {
        save_close(lease, path, name).await?;
    } else {
        close(lease, path).await?;
    }
    open(lease, path).await?;
    let readback = get(
        lease,
        "/get_firmware_service_evidence",
        &[
            ("program", path),
            ("scope_sha256", scope),
            ("evidence_sha256", hash),
        ],
    )
    .await?;
    if readback["success"] != true
        || readback["scope_sha256"] != scope
        || readback["program_identity"] != result["program_identity"]
        || readback["evidence_sha256"] != hash
        || readback["records"]
            .as_array()
            .is_none_or(|rows| rows.len() as u64 != count)
    {
        return Err(EngineError::Rejected(
            "Native static service evidence differs after reopen".into(),
        ));
    }
    progress.static_service_observations += count;
    checkpoint(
        progress,
        json!({"event":"service_evidence_verified","path":path,
        "evidence_sha256":hash,"observations":count,"kind":"typed_static_service_call",
        "diagnostics":diagnostics}),
    )?;
    Ok(Some(hash.to_owned()))
}

async fn link_services(
    lease: &mut ProjectLease<'_>,
    source: &str,
    target: &str,
    scope: &str,
    identities: &BTreeMap<String, Value>,
    digests: &BTreeMap<String, String>,
) -> Result<Value, EngineError> {
    let value = request(
        lease,
        Method::POST,
        "/link_firmware_service_dependencies",
        &[("program", source), ("target_program", target)],
        Some(Arguments::from_iter([
            ("scope_sha256".into(), json!(scope)),
            ("dry_run".into(), json!(false)),
            ("source_evidence_sha256".into(), json!(digests[source])),
            ("target_evidence_sha256".into(), json!(digests[target])),
        ])),
        Duration::from_secs(60),
    )
    .await?;
    if value["success"] != true
        || value["dry_run"] != false
        || value["scope_sha256"] != scope
        || value["kind"] != "static_service_dependency"
        || value["resolved_calls"] != 0
        || value["source_identity"] != identities[source]
        || value["target_identity"] != identities[target]
        || value["relation_count"]
            .as_u64()
            .and_then(|n| {
                n.checked_add(value["dispatch_relation_count"].as_u64().unwrap_or(0))
                    .and_then(|n| {
                        n.checked_add(value["interface_candidate_count"].as_u64().unwrap_or(0))
                    })
            })
            .is_none_or(|n| n > 4096)
        || value["changed"].as_bool().is_none()
        || !digest(&value["relation_sha256"])
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(value)
}

pub(crate) async fn link_scope(
    lease: &mut ProjectLease<'_>,
    paths: &[String],
    scope: &str,
    services: bool,
    cancel: &watch::Receiver<bool>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let mut identities = BTreeMap::new();
    let mut service_digests = BTreeMap::new();
    let mut by_guid: BTreeMap<Uuid, ProgramBits> = BTreeMap::new();
    let mut by_ffs: BTreeMap<(String, Uuid), ProgramBits> = BTreeMap::new();
    let mut order_terms = Vec::new();
    let mut push_terms = Vec::new();
    let mut ordered: Vec<_> = paths.iter().collect();
    ordered.sort_unstable();
    let indices: BTreeMap<_, _> = ordered
        .iter()
        .enumerate()
        .map(|(i, p)| (p.as_str(), i))
        .collect();
    if indices.len() != paths.len() {
        return Err(EngineError::InvalidResponse);
    }
    let mut pairs = PairPlan::new(paths.len())?;
    let mut observations = 0usize;
    progress.stage = "guid_inventory".into();
    for path in paths {
        if *cancel.borrow() {
            return Ok(false);
        }
        progress.current_program = Some(path.clone());
        let name = open(lease, path).await?;
        if services {
            match collect_services(lease, path, &name, scope, progress, checkpoint).await {
                Ok(Some(digest)) => {
                    service_digests.insert(path.clone(), digest);
                }
                Ok(None) => progress.service_evidence_incomplete = true,
                Err(EngineError::Rejected(_)) if lease.confirmed() => {
                    exact_handles(lease, &[path]).await?;
                    progress.service_evidence_incomplete = true;
                    checkpoint(
                        progress,
                        json!({"event":"service_evidence_incomplete","path":path,"reason":"confirmed native rejection"}),
                    )?;
                }
                Err(error) => return Err(error),
            }
        }
        progress.stage = "guid_inventory".into();
        let result = get(
            lease,
            "/collect_firmware_guid_evidence",
            &[("program", path), ("scope_sha256", scope)],
        )
        .await;
        let result = match result {
            Ok(v) => v,
            Err(EngineError::Rejected(_)) if lease.confirmed() => {
                close(lease, path).await?;
                checkpoint(
                    progress,
                    json!({"event":"guid_inventory_incomplete","path":path,"reason":"native evidence rejected"}),
                )?;
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        close(lease, path).await?;
        if result["success"] != true
            || result["complete"] != true
            || result["scope_sha256"] != scope
            || result["evidence_kind"] != "defined_efi_guid"
            || !identity(&result["program_identity"], path)
        {
            checkpoint(
                progress,
                json!({"event":"guid_inventory_incomplete","path":path}),
            )?;
            return Ok(false);
        }
        let rows = result["observations"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?;
        observations = observations.saturating_add(rows.len());
        if rows.len() > 2048 || observations > MAX_OBSERVATIONS {
            return Ok(false);
        }
        for row in rows {
            if row["evidence_kind"] != "defined_efi_guid" {
                return Err(EngineError::InvalidResponse);
            }
            let guid = Uuid::parse_str(row["guid"].as_str().ok_or(EngineError::InvalidResponse)?)
                .map_err(|_| EngineError::InvalidResponse)?;
            if guid.is_nil() {
                return Err(EngineError::InvalidResponse);
            }
            mark(
                by_guid.entry(guid).or_insert([0; WORDS]),
                indices[path.as_str()],
            );
        }
        // FFS identities are only meaningful inside one verified container.
        if let Some(container) = result.get("firmware_container_sha256") {
            let container = container.as_str().ok_or(EngineError::InvalidResponse)?;
            if !container.is_empty() {
                if !crate::firmware_job::valid_sha(container)
                    || result["dispatch_complete"].as_bool().is_none()
                {
                    return Err(EngineError::InvalidResponse);
                }
                progress.dispatch_incomplete |= result["dispatch_complete"] == false;
                let id = Uuid::parse_str(
                    result["ffs_guid"]
                        .as_str()
                        .ok_or(EngineError::InvalidResponse)?,
                )
                .map_err(|_| EngineError::InvalidResponse)?;
                if id.is_nil() {
                    return Err(EngineError::InvalidResponse);
                }
                let index = indices[path.as_str()];
                mark(
                    by_ffs
                        .entry((container.to_owned(), id))
                        .or_insert([0; WORDS]),
                    index,
                );
                for (field, terms) in [
                    ("dispatch_order_guids", &mut order_terms),
                    ("dispatch_push_guids", &mut push_terms),
                ] {
                    let values = result[field]
                        .as_array()
                        .ok_or(EngineError::InvalidResponse)?;
                    observations = observations.saturating_add(values.len());
                    if values.len() > 4096 || observations > MAX_OBSERVATIONS {
                        return Ok(false);
                    }
                    for value in values {
                        let guid =
                            Uuid::parse_str(value.as_str().ok_or(EngineError::InvalidResponse)?)
                                .map_err(|_| EngineError::InvalidResponse)?;
                        terms.push((index, container.to_owned(), guid));
                    }
                }
            }
        }
        let old = result["previous_targets"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?;
        if old.len() > 512 {
            return Ok(false);
        }
        for t in old {
            let t = t
                .as_str()
                .filter(|t| *t != path && indices.contains_key(*t))
                .ok_or(EngineError::InvalidResponse)?;
            pairs.insert(indices[path.as_str()], indices[t]);
        }
        if services {
            let prior = result["previous_service_targets"]
                .as_array()
                .ok_or(EngineError::InvalidResponse)?;
            if prior.len() > 512 {
                return Ok(false);
            }
            for item in prior {
                let t = item
                    .as_str()
                    .filter(|t| *t != path && indices.contains_key(*t))
                    .ok_or(EngineError::InvalidResponse)?;
                pairs.insert(indices[path.as_str()], indices[t]);
            }
        }
        if let Some(bound) = result.get("bound_targets") {
            let targets = bound.as_array().ok_or(EngineError::InvalidResponse)?;
            if targets.len() > 512 {
                return Ok(false);
            }
            for target in targets {
                let t = target.as_str().ok_or(EngineError::InvalidResponse)?;
                if t != path && indices.contains_key(t) {
                    pairs.insert(indices[path.as_str()], indices[t]);
                }
            }
        }
        identities.insert(path.clone(), result["program_identity"].clone());
    }
    for group in by_guid.values() {
        if *cancel.borrow() {
            return Ok(false);
        }
        pairs.add_group(group);
    }
    for (source, container, guid) in order_terms {
        if let Some(group) = by_ffs.get(&(container, guid)) {
            for target in 0..ordered.len() {
                if contains(group, target) {
                    pairs.insert(source, target);
                }
            }
        } else {
            progress.dispatch_incomplete = true;
        }
    }
    if services {
        for (source, _, guid) in push_terms {
            // The Java owner verifies the container and actual publication.
            // A GUID occurrence is only a way to plan the comparison.
            if let Some(group) = by_guid.get(&guid) {
                for target in 0..ordered.len() {
                    if contains(group, target) {
                        pairs.insert(source, target);
                    }
                }
            }
        }
    }
    progress.stage = "guid_candidate_links".into();
    checkpoint(
        progress,
        json!({"event":"guid_candidate_plan","scope_sha256":scope,
        "observations":observations,"pairs":pairs.len(),"kind":"candidate_guid_match"}),
    )?;
    for (a, b) in pairs.pairs() {
        let source = ordered[a].clone();
        let target = ordered[b].clone();
        if *cancel.borrow() {
            return Ok(false);
        }
        progress.current_program = Some(source.clone());
        let name = open(lease, &source).await?;
        open_target(lease, &source, &target).await?;
        let result = request(
            lease,
            Method::POST,
            "/link_firmware_guid_candidates",
            &[("program", &source), ("target_program", &target)],
            Some(Arguments::from_iter([
                ("scope_sha256".into(), json!(scope)),
                ("dry_run".into(), json!(false)),
            ])),
            Duration::from_secs(60),
        )
        .await?;
        let count = result["relation_count"]
            .as_u64()
            .filter(|n| *n <= 4096)
            .ok_or(EngineError::InvalidResponse)?;
        let bindings = result["native_import_binding_count"].as_u64().unwrap_or(0);
        let dispatch = result["dispatch_relation_count"].as_u64().unwrap_or(0);
        if count
            .checked_add(bindings)
            .and_then(|n| n.checked_add(dispatch))
            .is_none_or(|n| n > 4096)
        {
            return Err(EngineError::InvalidResponse);
        }
        if result["success"] != true
            || result["dry_run"] != false
            || result["kind"] != "candidate_guid_match"
            || result["resolved_calls"] != 0
            || result["scope_sha256"] != scope
            || result["source_identity"] != identities[&source]
            || result["target_identity"] != identities[&target]
            || !digest(&result["relation_sha256"])
        {
            return Err(EngineError::InvalidResponse);
        }
        let service_result = if services
            && service_digests.contains_key(&source)
            && service_digests.contains_key(&target)
        {
            Some(
                link_services(
                    lease,
                    &source,
                    &target,
                    scope,
                    &identities,
                    &service_digests,
                )
                .await?,
            )
        } else {
            None
        };
        close_target(lease, &source, &target).await?;
        if result["changed"]
            .as_bool()
            .ok_or(EngineError::InvalidResponse)?
            || service_result
                .as_ref()
                .is_some_and(|v| v["changed"] == true)
        {
            save_close(lease, &source, &name).await?;
        } else {
            close(lease, &source).await?;
        }
        open(lease, &source).await?;
        let readback = get(
            lease,
            "/get_firmware_guid_relations",
            &[
                ("program", &source),
                ("target_path", &target),
                ("scope_sha256", scope),
            ],
        )
        .await?;
        if readback["success"] != true
            || readback["kind"] != "candidate_guid_match"
            || readback["source_identity"] != identities[&source]
            || readback["target_path"] != target
            || readback["scope_sha256"] != scope
            || readback["relation_count"] != count
            || readback["native_import_binding_count"]
                .as_u64()
                .unwrap_or(0)
                != bindings
            || readback["dispatch_relation_count"].as_u64().unwrap_or(0) != dispatch
            || readback["relation_sha256"] != result["relation_sha256"]
        {
            return Err(EngineError::Rejected(
                "Native GUID candidate relation readback differs".into(),
            ));
        }
        if let Some(service) = service_result {
            let current = get(
                lease,
                "/get_firmware_service_dependencies",
                &[
                    ("program", &source),
                    ("target_path", &target),
                    ("scope_sha256", scope),
                ],
            )
            .await?;
            if current["success"] != true
                || current["kind"] != "static_service_dependency"
                || current["source_identity"] != identities[&source]
                || current["target_path"] != target
                || current["scope_sha256"] != scope
                || current["relation_count"] != service["relation_count"]
                || current["dispatch_relation_count"].as_u64().unwrap_or(0)
                    != service["dispatch_relation_count"].as_u64().unwrap_or(0)
                || current["interface_candidate_count"].as_u64().unwrap_or(0)
                    != service["interface_candidate_count"].as_u64().unwrap_or(0)
                || current["relation_sha256"] != service["relation_sha256"]
                || current["resolved_calls"] != 0
            {
                return Err(EngineError::Rejected(
                    "Native static dependency readback differs".into(),
                ));
            }
            progress.dispatch_relations += service["dispatch_relation_count"].as_u64().unwrap_or(0);
            progress.interface_method_candidates +=
                service["interface_candidate_count"].as_u64().unwrap_or(0);
            progress.static_service_dependencies += service["relation_count"]
                .as_u64()
                .ok_or(EngineError::InvalidResponse)?;
            checkpoint(
                progress,
                json!({"event":"service_dependency_pair_verified","source":source,
                "target":target,"relation_count":service["relation_count"],"dispatch_relation_count":service["dispatch_relation_count"],"interface_candidate_count":service["interface_candidate_count"],
                "relation_sha256":service["relation_sha256"],"kind":"static_service_dependency","resolved_calls":0}),
            )?;
        }
        close(lease, &source).await?;
        progress.guid_candidate_pairs += 1;
        progress.guid_candidate_relations += count;
        progress.native_import_bindings += bindings;
        progress.dispatch_relations += dispatch;
        checkpoint(
            progress,
            json!({"event":"guid_candidate_pair_verified","source":source,"target":target,
            "relation_count":count,"native_import_binding_count":bindings,"dispatch_relation_count":dispatch,"relation_sha256":result["relation_sha256"],"kind":"candidate_guid_match"}),
        )?;
        if progress.guid_candidate_relations
            + progress.native_import_bindings
            + progress.static_service_dependencies
            + progress.dispatch_relations
            + progress.interface_method_candidates
            > MAX_EDGES
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod planner_tests {
    use super::*;

    #[test]
    fn shared_guid_in_33_programs_retains_all_directed_pairs() {
        let mut group = [0; WORDS];
        for index in 0..33 {
            mark(&mut group, index);
        }
        let mut plan = PairPlan::new(33).unwrap();
        plan.insert(0, 1);
        plan.add_group(&group);
        plan.add_group(&group);
        assert_eq!(plan.len(), 1056);
        assert_eq!(plan.pairs().count(), 1056);
        assert!(plan.pairs().all(|(a, b)| a != b));
    }

    #[test]
    fn bounded_dense_plan_includes_cross_word_and_prior_pairs() {
        let mut group = [0; WORDS];
        for index in 0..MAX_PROGRAMS - 1 {
            mark(&mut group, index);
        }
        let mut plan = PairPlan::new(MAX_PROGRAMS).unwrap();
        plan.insert(MAX_PROGRAMS - 1, 64);
        plan.add_group(&group);
        assert_eq!(plan.len(), (MAX_PROGRAMS - 1) * (MAX_PROGRAMS - 2) + 1);
        assert!(plan.pairs().any(|p| p == (MAX_PROGRAMS - 1, 64)));
        assert!(!plan.pairs().any(|p| p == (64, MAX_PROGRAMS - 1)));
        assert!(PairPlan::new(MAX_PROGRAMS + 1).is_err());
    }
}
