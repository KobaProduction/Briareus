//! Candidate GUID relations are native Program property maps, not call edges.
//! Index complete scope evidence before writing anything. One project owner
//! verifies exact paths and saved readback, including on legacy pair workers.
pub(crate) mod batch;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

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
    fn retain_incident(&mut self, changed: &ProgramBits) {
        for (index, row) in self.0.iter_mut().enumerate() {
            if !contains(changed, index) {
                for (word, mask) in row.iter_mut().zip(changed) {
                    *word &= mask;
                }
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

const GUID_RELATION_CONTRACTS: &[Contract] = &[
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

const SERVICE_RELATION_CONTRACTS: &[Contract] = &[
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
];

pub(crate) fn available(schema: &NativeSchema) -> bool {
    matches_contracts(schema, GUID_RELATION_CONTRACTS)
}

pub(crate) fn services_available(schema: &NativeSchema) -> bool {
    available(schema) && matches_contracts(schema, SERVICE_RELATION_CONTRACTS)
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
        crate::dispatch::NativeRequest::scoped(
            Method::POST,
            "/close_program",
            &[],
            Some(Arguments::from_iter([
                ("name".into(), json!(target)),
                ("save".into(), json!(true)),
            ])),
            Duration::from_secs(60),
        ),
    )
    .await?;
    if value["closed_count"] != 1 {
        return Err(EngineError::InvalidResponse);
    }
    exact_handles(lease, &[source]).await
}

struct ServiceProof {
    hash: String,
    count: u64,
    changed: bool,
}

fn valid_service_response(result: &Value, target: &ScanTarget<'_>) -> bool {
    result["success"] == true
        && result["dry_run"] == false
        && result["scope_sha256"] == target.scope
        && result["kind"] == "typed_static_service_call"
        && identity(&result["program_identity"], target.path)
}

fn service_diagnostics(result: &Value) -> Result<Value, EngineError> {
    let Some(value) = result.get("diagnostics") else {
        return Ok(json!({}));
    };
    let entries = value.as_object().ok_or(EngineError::InvalidResponse)?;
    if entries.len() > 64
        || entries.iter().any(|(key, count)| {
            key.is_empty()
                || key.len() > 128
                || !key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                || count.as_u64().is_none_or(|number| number > 250_000)
        })
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(value.clone())
}

fn confirmed_service_digest(result: &Value) -> Result<String, EngineError> {
    if !digest(&result["evidence_sha256"]) {
        return Err(EngineError::InvalidResponse);
    }
    Ok(result["evidence_sha256"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?
        .into())
}

async fn requested_service_analysis(
    lease: &mut ProjectLease<'_>,
    target: &ScanTarget<'_>,
) -> Result<Value, EngineError> {
    request(
        lease,
        crate::dispatch::NativeRequest::scoped(
            Method::POST,
            "/analyze_firmware_services",
            &[("program", target.path)],
            Some(Arguments::from_iter([
                ("scope_sha256".into(), json!(target.scope)),
                ("dry_run".into(), json!(false)),
            ])),
            Duration::from_secs(60),
        ),
    )
    .await
}

fn valid_guid_checkpoint(
    path: &str,
    result: &Value,
    target: &ScanTarget<'_>,
    progress: &Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    if !valid_guid_record(result, target) {
        incomplete_guid_inventory(path, progress, checkpoint)?;
        return Ok(false);
    }
    Ok(true)
}

struct PairVerification<'a, 'b> {
    pair: &'a PairIdentity,
    context: &'a PairContext<'b>,
    results: &'a PairResults,
}

fn service_proof(result: &Value) -> Result<ServiceProof, EngineError> {
    let count = result["observation_count"]
        .as_u64()
        .filter(|number| *number <= 2048)
        .ok_or(EngineError::InvalidResponse)?;
    let hash = confirmed_service_digest(result)?;
    let changed = result["changed"]
        .as_bool()
        .ok_or(EngineError::InvalidResponse)?;
    Ok(ServiceProof {
        hash,
        count,
        changed,
    })
}

fn valid_service_readback(
    readback: &Value,
    result: &Value,
    target: &ScanTarget<'_>,
    proof: &ServiceProof,
) -> bool {
    readback["success"] == true
        && readback["scope_sha256"] == target.scope
        && readback["program_identity"] == result["program_identity"]
        && readback["evidence_sha256"] == proof.hash
        && readback["records"]
            .as_array()
            .is_some_and(|rows| rows.len() as u64 == proof.count)
}

async fn persist_service_program(
    lease: &mut ProjectLease<'_>,
    target: &ScanTarget<'_>,
    proof: &ServiceProof,
) -> Result<(), EngineError> {
    if proof.changed {
        save_close(lease, target.path, target.name).await?;
    } else {
        close(lease, target.path).await?;
    }
    open(lease, target.path).await?;
    Ok(())
}

async fn verify_service_artifact(
    lease: &mut ProjectLease<'_>,
    target: &ScanTarget<'_>,
    result: &Value,
    proof: &ServiceProof,
) -> Result<(), EngineError> {
    let readback = get(
        lease,
        "/get_firmware_service_evidence",
        &[
            ("program", target.path),
            ("scope_sha256", target.scope),
            ("evidence_sha256", &proof.hash),
        ],
    )
    .await?;
    if !valid_service_readback(&readback, result, target, proof) {
        return Err(EngineError::Rejected(
            "Native static service evidence differs after reopen".into(),
        ));
    }
    Ok(())
}

fn incomplete_service_record(
    result: &Value,
    diagnostics: Value,
    target: &ScanTarget<'_>,
    progress: &Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    checkpoint(
        progress,
        json!({"event":"service_evidence_incomplete",
        "path":target.path,"bounded":result["bounded"],
        "decompile_failures":result["decompile_failures"],
        "diagnostics":diagnostics}),
    )
}

fn verified_service_record(
    target: &ScanTarget<'_>,
    proof: &ServiceProof,
    diagnostics: Value,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    progress.static_service_observations += proof.count;
    checkpoint(
        progress,
        json!({"event":"service_evidence_verified",
        "path":target.path,"evidence_sha256":proof.hash,
        "observations":proof.count,"kind":"typed_static_service_call",
        "diagnostics":diagnostics}),
    )
}

async fn collect_services(
    lease: &mut ProjectLease<'_>,
    target: &ScanTarget<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<String>, EngineError> {
    progress.stage = "firmware_service_evidence".into();
    let result = requested_service_analysis(lease, target).await?;
    if !valid_service_response(&result, target) {
        return Err(EngineError::InvalidResponse);
    }
    let diagnostics = service_diagnostics(&result)?;
    if result["complete"] != true || result["persisted"] != true {
        incomplete_service_record(&result, diagnostics, target, progress, checkpoint)?;
        return Ok(None);
    }
    let proof = service_proof(&result)?;
    persist_service_program(lease, target, &proof).await?;
    verify_service_artifact(lease, target, &result, &proof).await?;
    verified_service_record(target, &proof, diagnostics, progress, checkpoint)?;
    Ok(Some(proof.hash))
}

fn service_link_payload(pair: &PairIdentity, context: &PairContext<'_>) -> Arguments {
    Arguments::from_iter([
        ("scope_sha256".into(), json!(context.scope)),
        ("dry_run".into(), json!(false)),
        (
            "source_evidence_sha256".into(),
            json!(context.service_digests[&pair.source]),
        ),
        (
            "target_evidence_sha256".into(),
            json!(context.service_digests[&pair.target]),
        ),
    ])
}

fn service_link_count(value: &Value) -> Result<u64, EngineError> {
    value["relation_count"]
        .as_u64()
        .and_then(|count| count.checked_add(value["dispatch_relation_count"].as_u64().unwrap_or(0)))
        .and_then(|count| {
            count.checked_add(value["interface_candidate_count"].as_u64().unwrap_or(0))
        })
        .filter(|count| *count <= 4096)
        .ok_or(EngineError::InvalidResponse)
}

fn valid_service_link(value: &Value, pair: &PairIdentity, context: &PairContext<'_>) -> bool {
    value["success"] == true
        && value["dry_run"] == false
        && value["scope_sha256"] == context.scope
        && value["kind"] == "static_service_dependency"
        && value["resolved_calls"] == 0
        && value["source_identity"] == context.identities[&pair.source]
        && value["target_identity"] == context.identities[&pair.target]
        && service_link_count(value).is_ok()
        && value["changed"].as_bool().is_some()
        && digest(&value["relation_sha256"])
}

async fn link_services(
    lease: &mut ProjectLease<'_>,
    pair: &PairIdentity,
    context: &PairContext<'_>,
) -> Result<Value, EngineError> {
    let value = request(
        lease,
        crate::dispatch::NativeRequest::scoped(
            Method::POST,
            "/link_firmware_service_dependencies",
            &[("program", &pair.source), ("target_program", &pair.target)],
            Some(service_link_payload(pair, context)),
            Duration::from_secs(60),
        ),
    )
    .await?;
    if !valid_service_link(&value, pair, context) {
        return Err(EngineError::InvalidResponse);
    }
    Ok(value)
}

#[derive(Clone, Copy)]
pub(crate) enum LinkMode {
    GuidOnly,
    IncludeServices,
}

pub(crate) struct LinkOptions<'a> {
    pub(crate) refresh: &'a [String],
    pub(crate) paths: &'a [String],
    pub(crate) scope: &'a str,
    pub(crate) mode: LinkMode,
    pub(crate) cancel: &'a watch::Receiver<bool>,
}

impl LinkOptions<'_> {
    fn services(&self) -> bool {
        matches!(self.mode, LinkMode::IncludeServices)
    }
}

struct RelationPlan {
    ordered: Vec<String>,
    indices: BTreeMap<String, usize>,
    identities: BTreeMap<String, Value>,
    service_digests: BTreeMap<String, String>,
    by_guid: BTreeMap<Uuid, ProgramBits>,
    by_ffs: BTreeMap<(String, Uuid), ProgramBits>,
    order_terms: Vec<(usize, String, Uuid)>,
    push_terms: Vec<(usize, String, Uuid)>,
    pairs: PairPlan,
    observations: usize,
}

fn relation_indices(
    paths: &[String],
) -> Result<(Vec<String>, BTreeMap<String, usize>), EngineError> {
    let mut ordered = paths.to_vec();
    ordered.sort_unstable();
    let indices = ordered
        .iter()
        .enumerate()
        .map(|(index, path)| (path.clone(), index))
        .collect::<BTreeMap<_, _>>();
    if indices.len() != paths.len() {
        return Err(EngineError::InvalidResponse);
    }
    Ok((ordered, indices))
}

fn guid_observation(row: &Value) -> Result<Uuid, EngineError> {
    if row["evidence_kind"] != "defined_efi_guid" {
        return Err(EngineError::InvalidResponse);
    }
    let guid = Uuid::parse_str(row["guid"].as_str().ok_or(EngineError::InvalidResponse)?)
        .map_err(|_| EngineError::InvalidResponse)?;
    if guid.is_nil() {
        return Err(EngineError::InvalidResponse);
    }
    Ok(guid)
}

fn ffs_guid(result: &Value) -> Result<Uuid, EngineError> {
    let id = Uuid::parse_str(
        result["ffs_guid"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?,
    )
    .map_err(|_| EngineError::InvalidResponse)?;
    if id.is_nil() {
        return Err(EngineError::InvalidResponse);
    }
    Ok(id)
}

fn firmware_container(result: &Value) -> Result<Option<&str>, EngineError> {
    let Some(container) = result.get("firmware_container_sha256") else {
        return Ok(None);
    };
    let container = container.as_str().ok_or(EngineError::InvalidResponse)?;
    if container.is_empty() {
        return Ok(None);
    }
    if !crate::firmware_job::valid_sha(container) || result["dispatch_complete"].as_bool().is_none()
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(Some(container))
}
impl RelationPlan {
    fn new(paths: &[String]) -> Result<Self, EngineError> {
        let (ordered, indices) = relation_indices(paths)?;
        Ok(Self {
            ordered,
            indices,
            identities: BTreeMap::new(),
            service_digests: BTreeMap::new(),
            by_guid: BTreeMap::new(),
            by_ffs: BTreeMap::new(),
            order_terms: Vec::new(),
            push_terms: Vec::new(),
            pairs: PairPlan::new(paths.len())?,
            observations: 0,
        })
    }
}

struct ScanContext<'a, 'b> {
    options: &'a LinkOptions<'b>,
    plan: &'a mut RelationPlan,
}

fn index_guid_rows(
    plan: &mut RelationPlan,
    path: &str,
    result: &Value,
) -> Result<bool, EngineError> {
    let rows = result["observations"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    plan.observations = plan.observations.saturating_add(rows.len());
    if rows.len() > 2048 || plan.observations > MAX_OBSERVATIONS {
        return Ok(false);
    }
    for row in rows {
        let guid = guid_observation(row)?;
        mark(
            plan.by_guid.entry(guid).or_insert([0; WORDS]),
            plan.indices[path],
        );
    }
    Ok(true)
}

type DispatchTerm = (usize, String, Uuid);

fn read_dispatch_terms(
    result: &Value,
    field: &str,
    index: usize,
    container: &str,
) -> Result<Option<Vec<DispatchTerm>>, EngineError> {
    let values = result[field]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if values.len() > 4096 {
        return Ok(None);
    }
    let mut terms = Vec::with_capacity(values.len());
    for value in values {
        let guid = Uuid::parse_str(value.as_str().ok_or(EngineError::InvalidResponse)?)
            .map_err(|_| EngineError::InvalidResponse)?;
        terms.push((index, container.to_owned(), guid));
    }
    Ok(Some(terms))
}

fn append_dispatch_terms(
    plan: &mut RelationPlan,
    result: &Value,
    index: usize,
    container: &str,
) -> Result<bool, EngineError> {
    for field in ["dispatch_order_guids", "dispatch_push_guids"] {
        let Some(terms) = read_dispatch_terms(result, field, index, container)? else {
            return Ok(false);
        };
        plan.observations = plan.observations.saturating_add(terms.len());
        if plan.observations > MAX_OBSERVATIONS {
            return Ok(false);
        }
        match field {
            "dispatch_order_guids" => plan.order_terms.extend(terms),
            _ => plan.push_terms.extend(terms),
        }
    }
    Ok(true)
}

fn index_firmware(
    plan: &mut RelationPlan,
    path: &str,
    result: &Value,
    progress: &mut Progress,
) -> Result<bool, EngineError> {
    let Some(container) = firmware_container(result)? else {
        return Ok(true);
    };
    progress.dispatch_incomplete |= result["dispatch_complete"] == false;
    let id = ffs_guid(result)?;
    let index = plan.indices[path];
    mark(
        plan.by_ffs
            .entry((container.to_owned(), id))
            .or_insert([0; WORDS]),
        index,
    );
    append_dispatch_terms(plan, result, index, container)
}

fn record_prior_targets(
    plan: &mut RelationPlan,
    source: &str,
    rows: &[Value],
) -> Result<bool, EngineError> {
    if rows.len() > MAX_PROGRAMS {
        return Ok(false);
    }
    for row in rows {
        let target = row
            .as_str()
            .filter(|target| *target != source && plan.indices.contains_key(*target))
            .ok_or(EngineError::InvalidResponse)?;
        plan.pairs
            .insert(plan.indices[source], plan.indices[target]);
    }
    Ok(true)
}

fn record_bound_targets(
    plan: &mut RelationPlan,
    source: &str,
    rows: &[Value],
) -> Result<bool, EngineError> {
    if rows.len() > MAX_PROGRAMS {
        return Ok(false);
    }
    for row in rows {
        let target = row.as_str().ok_or(EngineError::InvalidResponse)?;
        if target != source && plan.indices.contains_key(target) {
            plan.pairs
                .insert(plan.indices[source], plan.indices[target]);
        }
    }
    Ok(true)
}

fn append_prior_service_targets(
    plan: &mut RelationPlan,
    path: &str,
    result: &Value,
) -> Result<bool, EngineError> {
    let rows = result["previous_service_targets"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    record_prior_targets(plan, path, rows)
}

fn append_bound_targets(
    plan: &mut RelationPlan,
    path: &str,
    result: &Value,
) -> Result<bool, EngineError> {
    let Some(value) = result.get("bound_targets") else {
        return Ok(true);
    };
    let targets = value.as_array().ok_or(EngineError::InvalidResponse)?;
    record_bound_targets(plan, path, targets)
}

fn plan_guid_groups(plan: &mut RelationPlan, cancel: &watch::Receiver<bool>) -> bool {
    for group in plan.by_guid.values() {
        if *cancel.borrow() {
            return false;
        }
        plan.pairs.add_group(group);
    }
    true
}

fn plan_dispatch_order(plan: &mut RelationPlan, progress: &mut Progress) {
    for (source, container, guid) in std::mem::take(&mut plan.order_terms) {
        if let Some(group) = plan.by_ffs.get(&(container, guid)).copied() {
            add_targets(plan, source, &group);
        } else {
            progress.dispatch_incomplete = true;
        }
    }
}

fn plan_dispatch_push(plan: &mut RelationPlan) {
    for (source, _, guid) in std::mem::take(&mut plan.push_terms) {
        if let Some(group) = plan.by_guid.get(&guid).copied() {
            add_targets(plan, source, &group);
        }
    }
}

fn index_prior_targets(
    plan: &mut RelationPlan,
    path: &str,
    result: &Value,
    services: bool,
) -> Result<bool, EngineError> {
    let old = result["previous_targets"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if !record_prior_targets(plan, path, old)? {
        return Ok(false);
    }
    if services && !append_prior_service_targets(plan, path, result)? {
        return Ok(false);
    }
    append_bound_targets(plan, path, result)
}

struct ScanTarget<'a> {
    path: &'a String,
    name: &'a str,
    scope: &'a str,
}

async fn rejected_guid_inventory(
    lease: &mut ProjectLease<'_>,
    target: &ScanTarget<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    close(lease, target.path).await?;
    checkpoint(
        progress,
        json!({"event":"guid_inventory_incomplete",
        "path":target.path,"reason":"native evidence rejected"}),
    )?;
    Ok(None)
}

async fn rejected_service_evidence(
    lease: &mut ProjectLease<'_>,
    target: &ScanTarget<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    exact_handles(lease, &[target.path]).await?;
    progress.service_evidence_incomplete = true;
    checkpoint(
        progress,
        json!({"event":"service_evidence_incomplete",
        "path":target.path,"reason":"confirmed native rejection"}),
    )
}

fn record_service_digest(
    context: &mut ScanContext<'_, '_>,
    target: &ScanTarget<'_>,
    digest: String,
) {
    context
        .plan
        .service_digests
        .insert(target.path.clone(), digest);
}

fn incomplete_guid_inventory(
    path: &str,
    progress: &Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    checkpoint(
        progress,
        json!({"event":"guid_inventory_incomplete","path":path}),
    )
}

async fn scan_services(
    lease: &mut ProjectLease<'_>,
    context: &mut ScanContext<'_, '_>,
    target: &ScanTarget<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    if !context.options.services() {
        return Ok(());
    }
    match collect_services(lease, target, progress, checkpoint).await {
        Ok(Some(digest)) => record_service_digest(context, target, digest),
        Ok(None) => progress.service_evidence_incomplete = true,
        Err(EngineError::Rejected(_) | EngineError::CallerRejected(_)) if lease.confirmed() => {
            rejected_service_evidence(lease, target, progress, checkpoint).await?
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

async fn read_guid_evidence(
    lease: &mut ProjectLease<'_>,
    target: &ScanTarget<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    progress.stage = "guid_inventory".into();
    let result = get(
        lease,
        "/collect_firmware_guid_evidence",
        &[("program", target.path), ("scope_sha256", target.scope)],
    )
    .await;
    let value = match result {
        Ok(value) => value,
        Err(EngineError::Rejected(_) | EngineError::CallerRejected(_)) if lease.confirmed() => {
            return rejected_guid_inventory(lease, target, progress, checkpoint).await;
        }
        Err(error) => return Err(error),
    };
    close(lease, target.path).await?;
    Ok(Some(value))
}

fn valid_guid_record(result: &Value, target: &ScanTarget<'_>) -> bool {
    result["success"] == true
        && result["complete"] == true
        && result["scope_sha256"] == target.scope
        && result["evidence_kind"] == "defined_efi_guid"
        && identity(&result["program_identity"], target.path)
}

fn index_guid_record(
    context: &mut ScanContext<'_, '_>,
    target: &ScanTarget<'_>,
    result: &Value,
    progress: &mut Progress,
) -> Result<bool, EngineError> {
    let path = target.path.as_str();
    if !index_guid_rows(context.plan, path, result)?
        || !index_firmware(context.plan, path, result, progress)?
        || !index_prior_targets(context.plan, path, result, context.options.services())?
    {
        return Ok(false);
    }
    context
        .plan
        .identities
        .insert(target.path.clone(), result["program_identity"].clone());
    Ok(true)
}

async fn scan_path(
    lease: &mut ProjectLease<'_>,
    context: &mut ScanContext<'_, '_>,
    path: &String,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    if *context.options.cancel.borrow() {
        return Ok(false);
    }
    progress.current_program = Some(path.clone());
    let name = open(lease, path).await?;
    let target = ScanTarget {
        path,
        name: &name,
        scope: context.options.scope,
    };
    scan_services(lease, context, &target, progress, checkpoint).await?;
    let Some(result) = read_guid_evidence(lease, &target, progress, checkpoint).await? else {
        return Ok(false);
    };
    if !valid_guid_checkpoint(path, &result, &target, progress, checkpoint)? {
        return Ok(false);
    }
    index_guid_record(context, &target, &result, progress)
}

fn add_targets(plan: &mut RelationPlan, source: usize, group: &ProgramBits) {
    for target in 0..plan.ordered.len() {
        if contains(group, target) {
            plan.pairs.insert(source, target);
        }
    }
}

fn plan_guid_pairs(
    plan: &mut RelationPlan,
    services: bool,
    cancel: &watch::Receiver<bool>,
    progress: &mut Progress,
) -> bool {
    if !plan_guid_groups(plan, cancel) {
        return false;
    }
    plan_dispatch_order(plan, progress);
    if services {
        plan_dispatch_push(plan);
    }
    true
}

struct PairContext<'a> {
    scope: &'a str,
    services: bool,
    identities: &'a BTreeMap<String, Value>,
    service_digests: &'a BTreeMap<String, String>,
}

struct PairIdentity {
    source: String,
    target: String,
}

struct PairResults {
    guid: Value,
    service: Option<Value>,
    counts: GuidCounts,
}

fn should_link_services(pair: &PairIdentity, context: &PairContext<'_>) -> bool {
    context.services
        && context.service_digests.contains_key(&pair.source)
        && context.service_digests.contains_key(&pair.target)
}

async fn link_guid(
    lease: &mut ProjectLease<'_>,
    pair: &PairIdentity,
    context: &PairContext<'_>,
) -> Result<Value, EngineError> {
    request(
        lease,
        crate::dispatch::NativeRequest::scoped(
            Method::POST,
            "/link_firmware_guid_candidates",
            &[("program", &pair.source), ("target_program", &pair.target)],
            Some(Arguments::from_iter([
                ("scope_sha256".into(), json!(context.scope)),
                ("dry_run".into(), json!(false)),
            ])),
            Duration::from_secs(60),
        ),
    )
    .await
}

async fn link_pair_actions(
    lease: &mut ProjectLease<'_>,
    pair: &PairIdentity,
    context: &PairContext<'_>,
) -> Result<PairResults, EngineError> {
    let guid = link_guid(lease, pair, context).await?;
    let counts = validate_guid_result(&guid, &pair.source, &pair.target, context)?;
    let service = if should_link_services(pair, context) {
        Some(link_services(lease, pair, context).await?)
    } else {
        None
    };
    Ok(PairResults {
        guid,
        service,
        counts,
    })
}

fn pair_changed(result: &PairResults) -> Result<bool, EngineError> {
    Ok(result.guid["changed"]
        .as_bool()
        .ok_or(EngineError::InvalidResponse)?
        || result
            .service
            .as_ref()
            .is_some_and(|value| value["changed"] == true))
}

async fn persist_pair(
    lease: &mut ProjectLease<'_>,
    pair: &PairIdentity,
    name: &str,
    result: &PairResults,
) -> Result<(), EngineError> {
    close_target(lease, &pair.source, &pair.target).await?;
    if pair_changed(result)? {
        save_close(lease, &pair.source, name).await?;
    } else {
        close(lease, &pair.source).await?;
    }
    open(lease, &pair.source).await?;
    Ok(())
}

async fn verify_guid_pair(
    lease: &mut ProjectLease<'_>,
    pair: &PairIdentity,
    context: &PairContext<'_>,
    result: &PairResults,
) -> Result<(), EngineError> {
    let readback = get(
        lease,
        "/get_firmware_guid_relations",
        &[
            ("program", &pair.source),
            ("target_path", &pair.target),
            ("scope_sha256", context.scope),
        ],
    )
    .await?;
    verified_guid_readback(&readback, &result.guid, pair, context, result.counts)
}

async fn verify_service_pair(
    lease: &mut ProjectLease<'_>,
    proof: PairVerification<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let Some(service) = &proof.results.service else {
        return Ok(());
    };
    let readback = get(
        lease,
        "/get_firmware_service_dependencies",
        &[
            ("program", &proof.pair.source),
            ("target_path", &proof.pair.target),
            ("scope_sha256", proof.context.scope),
        ],
    )
    .await?;
    verified_service_readback(&readback, service, proof.pair, proof.context)?;
    record_service(service, proof.pair, progress, checkpoint)
}

async fn persist_verified_pair(
    lease: &mut ProjectLease<'_>,
    proof: PairVerification<'_, '_>,
    name: &str,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    persist_pair(lease, proof.pair, name, proof.results).await?;
    verify_guid_pair(lease, proof.pair, proof.context, proof.results).await?;
    verify_service_pair(lease, proof, progress, checkpoint).await
}

async fn link_pair(
    lease: &mut ProjectLease<'_>,
    pair: PairIdentity,
    context: &PairContext<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    progress.current_program = Some(pair.source.clone());
    let name = open(lease, &pair.source).await?;
    open_target(lease, &pair.source, &pair.target).await?;
    let result = link_pair_actions(lease, &pair, context).await?;
    persist_verified_pair(
        lease,
        PairVerification {
            pair: &pair,
            context,
            results: &result,
        },
        &name,
        progress,
        checkpoint,
    )
    .await?;
    close(lease, &pair.source).await?;
    record_guid_pair(result.counts, &result.guid, &pair, progress, checkpoint)
}

#[derive(Clone, Copy)]
struct GuidCounts {
    relations: u64,
    imports: u64,
    dispatch: u64,
}

fn guid_counts(result: &Value) -> Result<GuidCounts, EngineError> {
    let relations = result["relation_count"]
        .as_u64()
        .filter(|value| *value <= 4096)
        .ok_or(EngineError::InvalidResponse)?;
    let imports = result["native_import_binding_count"].as_u64().unwrap_or(0);
    let dispatch = result["dispatch_relation_count"].as_u64().unwrap_or(0);
    if relations
        .checked_add(imports)
        .and_then(|n| n.checked_add(dispatch))
        .is_none_or(|sum| sum > 4096)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(GuidCounts {
        relations,
        imports,
        dispatch,
    })
}

fn validate_guid_result(
    result: &Value,
    source: &str,
    target: &str,
    context: &PairContext<'_>,
) -> Result<GuidCounts, EngineError> {
    let counts = guid_counts(result)?;
    if result["success"] != true
        || result["dry_run"] != false
        || result["kind"] != "candidate_guid_match"
        || result["resolved_calls"] != 0
        || result["scope_sha256"] != context.scope
        || result["source_identity"] != context.identities[source]
        || result["target_identity"] != context.identities[target]
        || !digest(&result["relation_sha256"])
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(counts)
}

fn confirmed_guid_counts(readback: &Value, counts: GuidCounts) -> bool {
    readback["relation_count"] == counts.relations
        && readback["native_import_binding_count"]
            .as_u64()
            .unwrap_or(0)
            == counts.imports
        && readback["dispatch_relation_count"].as_u64().unwrap_or(0) == counts.dispatch
}

fn confirmed_service_counts(current: &Value, service: &Value) -> bool {
    current["relation_count"] == service["relation_count"]
        && current["dispatch_relation_count"].as_u64().unwrap_or(0)
            == service["dispatch_relation_count"].as_u64().unwrap_or(0)
        && current["interface_candidate_count"].as_u64().unwrap_or(0)
            == service["interface_candidate_count"].as_u64().unwrap_or(0)
}

fn relation_pair(plan: &RelationPlan, a: usize, b: usize) -> PairIdentity {
    PairIdentity {
        source: plan.ordered[a].clone(),
        target: plan.ordered[b].clone(),
    }
}

fn plan_event(
    plan: &RelationPlan,
    options: &LinkOptions<'_>,
    progress: &Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    checkpoint(
        progress,
        json!({"event":"guid_candidate_plan",
        "scope_sha256":options.scope,"observations":plan.observations,
        "pairs":plan.pairs.len(),"kind":"candidate_guid_match"}),
    )
}

fn verified_guid_readback(
    readback: &Value,
    response: &Value,
    pair: &PairIdentity,
    context: &PairContext<'_>,
    counts: GuidCounts,
) -> Result<(), EngineError> {
    let source = pair.source.as_str();
    let target = pair.target.as_str();
    if readback["success"] != true
        || readback["kind"] != "candidate_guid_match"
        || readback["source_identity"] != context.identities[source]
        || readback["target_path"] != target
        || readback["scope_sha256"] != context.scope
        || !confirmed_guid_counts(readback, counts)
        || readback["relation_sha256"] != response["relation_sha256"]
    {
        return Err(EngineError::Rejected(
            "Native GUID candidate relation readback differs".into(),
        ));
    }
    Ok(())
}

fn verified_service_readback(
    current: &Value,
    service: &Value,
    pair: &PairIdentity,
    context: &PairContext<'_>,
) -> Result<(), EngineError> {
    let source = pair.source.as_str();
    let target = pair.target.as_str();
    if current["success"] != true
        || current["kind"] != "static_service_dependency"
        || current["source_identity"] != context.identities[source]
        || current["target_path"] != target
        || current["scope_sha256"] != context.scope
        || !confirmed_service_counts(current, service)
        || current["relation_sha256"] != service["relation_sha256"]
        || current["resolved_calls"] != 0
    {
        return Err(EngineError::Rejected(
            "Native static dependency readback differs".into(),
        ));
    }
    Ok(())
}

fn record_service(
    service: &Value,
    pair: &PairIdentity,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    progress.dispatch_relations += service["dispatch_relation_count"].as_u64().unwrap_or(0);
    progress.interface_method_candidates +=
        service["interface_candidate_count"].as_u64().unwrap_or(0);
    progress.static_service_dependencies += service["relation_count"]
        .as_u64()
        .ok_or(EngineError::InvalidResponse)?;
    checkpoint(
        progress,
        json!({"event":"service_dependency_pair_verified",
        "source":pair.source,"target":pair.target,"relation_count":service["relation_count"],
        "dispatch_relation_count":service["dispatch_relation_count"],
        "interface_candidate_count":service["interface_candidate_count"],
        "relation_sha256":service["relation_sha256"],
        "kind":"static_service_dependency","resolved_calls":0}),
    )
}

fn record_guid_pair(
    counts: GuidCounts,
    response: &Value,
    pair: &PairIdentity,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    progress.guid_candidate_pairs += 1;
    progress.guid_candidate_relations += counts.relations;
    progress.native_import_bindings += counts.imports;
    progress.dispatch_relations += counts.dispatch;
    checkpoint(
        progress,
        json!({"event":"guid_candidate_pair_verified",
        "source":pair.source,"target":pair.target,"relation_count":counts.relations,
        "native_import_binding_count":counts.imports,
        "dispatch_relation_count":counts.dispatch,
        "relation_sha256":response["relation_sha256"],"kind":"candidate_guid_match"}),
    )?;
    let edges = progress.guid_candidate_relations
        + progress.native_import_bindings
        + progress.static_service_dependencies
        + progress.dispatch_relations
        + progress.interface_method_candidates;
    Ok(edges <= MAX_EDGES)
}

async fn link_planned_pairs(
    lease: &mut ProjectLease<'_>,
    options: &LinkOptions<'_>,
    plan: &RelationPlan,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    progress.stage = "guid_candidate_links".into();
    plan_event(plan, options, progress, checkpoint)?;
    let context = PairContext {
        scope: options.scope,
        services: options.services(),
        identities: &plan.identities,
        service_digests: &plan.service_digests,
    };
    if lease.features().await.relation_batches {
        return batch::run(lease, plan, &context, options.cancel, progress, checkpoint).await;
    }
    for (a, b) in plan.pairs.pairs() {
        if *options.cancel.borrow() {
            return Ok(false);
        }
        let pair = relation_pair(plan, a, b);
        if !link_pair(lease, pair, &context, progress, checkpoint).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) async fn link_scope(
    lease: &mut ProjectLease<'_>,
    options: LinkOptions<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let mut plan = RelationPlan::new(options.paths)?;
    progress.stage = "guid_inventory".into();
    let mut complete = true;
    for path in options.paths {
        if *options.cancel.borrow() {
            return Ok(false);
        }
        let mut scan = ScanContext {
            options: &options,
            plan: &mut plan,
        };
        // Continue independent observations after a confirmed incomplete inventory.
        // A transport error still stops immediately. Never link a partial plan.
        complete &= scan_path(lease, &mut scan, path, progress, checkpoint).await?;
    }
    if !complete || !plan_guid_pairs(&mut plan, options.services(), options.cancel, progress) {
        return Ok(false);
    }
    if !options.refresh.is_empty() {
        let mut changed = [0; WORDS];
        for path in options.refresh {
            let index = plan
                .indices
                .get(path)
                .ok_or(EngineError::Invalid("Missing refresh endpoint"))?;
            mark(&mut changed, *index);
        }
        plan.pairs.retain_incident(&changed);
        checkpoint(
            progress,
            json!({"event":"incident_link_refresh","paths":options.refresh,
            "scope_sha256":options.scope,"full_graph":false}),
        )?;
    }
    link_planned_pairs(lease, &options, &plan, progress, checkpoint).await
}

/// Traverse only evidence-backed directed module dependencies. GUID matches
/// and DEPEX/ordering candidates are not proof of a mandatory dependency.
/// No second graph store: this is a transient projection of verified native
/// pair checkpoints, not current native state or runtime call resolution.
#[derive(Default)]
struct ClosureEvidence {
    inventory: Option<Value>,
    summary: Option<Value>,
    imports: BTreeMap<(String, String), u64>,
    dependencies: BTreeMap<(String, String), u64>,
    guid_count: u64,
    dispatch_count: u64,
    interfaces: u64,
}

fn closure_pair(record: &Value) -> Result<(String, String), EngineError> {
    let source = record["source"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?;
    let target = record["target"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?;
    if source == target
        || !crate::project_analysis::valid_path(source)
        || !crate::project_analysis::valid_path(target)
        || !digest(&record["relation_sha256"])
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok((source.to_owned(), target.to_owned()))
}

fn closure_count(record: &Value, field: &str) -> Result<u64, EngineError> {
    record[field]
        .as_u64()
        .filter(|n| *n <= 4096)
        .ok_or(EngineError::InvalidResponse)
}

fn optional_closure_count(record: &Value, field: &str) -> Result<u64, EngineError> {
    if record[field].is_null() {
        Ok(0)
    } else {
        closure_count(record, field)
    }
}

fn scope_inventory_paths(inventory: &Value) -> Result<BTreeSet<String>, EngineError> {
    let rows = inventory["programs"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    let mut paths = BTreeSet::new();
    for row in rows {
        let path = row["path"]
            .as_str()
            .filter(|path| crate::project_analysis::valid_path(path))
            .ok_or(EngineError::InvalidResponse)?;
        if !paths.insert(path.to_owned()) {
            return Err(EngineError::InvalidResponse);
        }
    }
    Ok(paths)
}

fn scope_identity(inventory: &Value) -> Result<&str, EngineError> {
    inventory["scope_sha256"]
        .as_str()
        .filter(|_| digest(&inventory["scope_sha256"]))
        .ok_or(EngineError::InvalidResponse)
}

fn summary_pairing(evidence: &ClosureEvidence, paths: &BTreeSet<String>, services: bool) -> bool {
    let paired = !services
        || (evidence.dependencies.len() == evidence.imports.len()
            && evidence
                .dependencies
                .keys()
                .all(|pair| evidence.imports.contains_key(pair)));
    let indexed = evidence
        .imports
        .keys()
        .all(|(source, target)| paths.contains(source) && paths.contains(target));
    paired && indexed
}

fn summary_counts(evidence: &ClosureEvidence, progress: &Progress) -> bool {
    evidence.imports.len() == progress.guid_candidate_pairs
        && evidence.imports.values().sum::<u64>() == progress.native_import_bindings
        && evidence.dependencies.values().sum::<u64>() == progress.static_service_dependencies
        && evidence.guid_count == progress.guid_candidate_relations
        && evidence.dispatch_count == progress.dispatch_relations
        && evidence.interfaces == progress.interface_method_candidates
}

fn append_reached(
    adjacency: &BTreeMap<&str, BTreeSet<&str>>,
    source: &str,
    reached: &mut BTreeSet<String>,
    pending: &mut Vec<String>,
) {
    if let Some(targets) = adjacency.get(source) {
        for target in targets {
            if reached.insert((*target).into()) {
                pending.push((*target).into());
            }
        }
    }
}
impl ClosureEvidence {
    fn parse(output: &str, services: bool) -> Result<Self, EngineError> {
        let mut evidence = Self::default();
        for line in output.lines() {
            let record = serde_json::from_str(line).map_err(|_| EngineError::InvalidResponse)?;
            evidence.accept(record, services)?;
        }
        Ok(evidence)
    }

    fn accept(&mut self, record: Value, services: bool) -> Result<(), EngineError> {
        match record["event"].as_str() {
            Some("inventory") if self.inventory.is_some() => {
                return Err(EngineError::InvalidResponse);
            }
            Some("inventory") => self.inventory = Some(record),
            Some("guid_candidate_summary") if self.summary.is_some() => {
                return Err(EngineError::InvalidResponse);
            }
            Some("guid_candidate_summary") => self.summary = Some(record),
            Some("guid_candidate_pair_verified") => self.accept_guid(&record)?,
            Some("service_dependency_pair_verified") => self.accept_service(&record, services)?,
            _ => {}
        }
        Ok(())
    }

    fn accept_guid(&mut self, record: &Value) -> Result<(), EngineError> {
        let pair = closure_pair(record)?;
        let imports = closure_count(record, "native_import_binding_count")?;
        if record["kind"] != "candidate_guid_match" || self.imports.insert(pair, imports).is_some()
        {
            return Err(EngineError::InvalidResponse);
        }
        self.guid_count += closure_count(record, "relation_count")?;
        self.dispatch_count += closure_count(record, "dispatch_relation_count")?;
        Ok(())
    }

    fn accept_service(&mut self, record: &Value, services: bool) -> Result<(), EngineError> {
        let pair = closure_pair(record)?;
        let count = closure_count(record, "relation_count")?;
        if !services
            || record["kind"] != "static_service_dependency"
            || record["resolved_calls"] != 0
            || self.dependencies.insert(pair, count).is_some()
        {
            return Err(EngineError::InvalidResponse);
        }
        self.dispatch_count += optional_closure_count(record, "dispatch_relation_count")?;
        self.interfaces += optional_closure_count(record, "interface_candidate_count")?;
        Ok(())
    }
}

impl ClosureEvidence {
    fn scope_paths(&self, progress: &Progress) -> Result<(String, BTreeSet<String>), EngineError> {
        let inventory = self
            .inventory
            .as_ref()
            .ok_or(EngineError::InvalidResponse)?;
        let scope = scope_identity(inventory)?;
        let paths = scope_inventory_paths(inventory)?;
        self.validate_scope(progress, inventory, &paths)?;
        Ok((scope.into(), paths))
    }

    fn validate_scope(
        &self,
        progress: &Progress,
        inventory: &Value,
        paths: &BTreeSet<String>,
    ) -> Result<(), EngineError> {
        if paths.is_empty()
            || paths.len() > MAX_PROGRAMS
            || paths.len() != progress.total
            || progress.verified != paths.len()
            || progress.failed != 0
            || progress.skipped != 0
            || inventory["inventory_sha256"].as_str() != progress.inventory_sha256.as_deref()
            || progress.guid_candidate_incomplete
            || progress.dispatch_incomplete
        {
            return Err(EngineError::Rejected(
                "Native dependency scope incomplete".into(),
            ));
        }
        Ok(())
    }

    fn validate_summary(
        &self,
        paths: &BTreeSet<String>,
        progress: &Progress,
        services: bool,
    ) -> Result<(), EngineError> {
        let summary = self.summary.as_ref().ok_or(EngineError::InvalidResponse)?;
        if summary["complete"] != true
            || summary["full_graph"] == false
            || summary["resolved_calls"] != 0
            || summary["dispatch_incomplete"] != false
            || summary["service_evidence_incomplete"] != progress.service_evidence_incomplete
            || summary["pairs"] != json!(self.imports.len())
            || !summary_pairing(self, paths, services)
            || !summary_counts(self, progress)
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok(())
    }

    fn walk(&self, roots: &BTreeSet<String>, with_services: bool) -> BTreeSet<String> {
        let mut reached = roots.clone();
        let mut pending = roots.iter().cloned().collect::<Vec<_>>();
        let mut adjacency = BTreeMap::<&str, BTreeSet<&str>>::new();
        Self::add_edges(&mut adjacency, &self.imports);
        if with_services {
            Self::add_edges(&mut adjacency, &self.dependencies);
        }
        while let Some(source) = pending.pop() {
            append_reached(&adjacency, &source, &mut reached, &mut pending);
        }
        reached
    }

    fn add_edges<'a>(
        adjacency: &mut BTreeMap<&'a str, BTreeSet<&'a str>>,
        edges: &'a BTreeMap<(String, String), u64>,
    ) {
        for ((source, target), count) in edges {
            if *count > 0 {
                adjacency.entry(source).or_default().insert(target);
            }
        }
    }
}

struct ClosureTraversal {
    roots: BTreeSet<String>,
    explicit: BTreeSet<String>,
    combined: BTreeSet<String>,
    conditional: BTreeSet<String>,
}

fn confirmed_closure_roots(
    roots: &[String],
    paths: &BTreeSet<String>,
) -> Result<BTreeSet<String>, EngineError> {
    let roots = roots.iter().cloned().collect::<BTreeSet<_>>();
    if roots.is_empty() || roots.len() > MAX_PROGRAMS || !roots.is_subset(paths) {
        return Err(EngineError::Invalid(
            "Dependency roots must be exact paths in the verified job scope",
        ));
    }
    Ok(roots)
}

fn traversed_closure(
    evidence: &ClosureEvidence,
    roots: BTreeSet<String>,
    services: bool,
) -> ClosureTraversal {
    let explicit = evidence.walk(&roots, false);
    let combined = evidence.walk(&roots, services);
    let conditional = combined.difference(&explicit).cloned().collect();
    ClosureTraversal {
        roots,
        explicit,
        combined,
        conditional,
    }
}

fn closure_payload(
    evidence: &ClosureEvidence,
    scope: String,
    scope_count: usize,
    traversal: ClosureTraversal,
    services: bool,
) -> Value {
    json!({"scope_sha256":scope,"roots":traversal.roots,
        "scope_program_count":scope_count,
        "native_import_paths":traversal.explicit,
        "dependency_paths":traversal.combined,
        "conditional_service_paths":traversal.conditional,
        "service_evidence_included":services,
        "guid_candidates_excluded":evidence.guid_count,
        "dispatch_candidates_excluded":evidence.dispatch_count,
        "interface_method_candidates":evidence.interfaces,
        "complete_for_recorded_graph":true,"current_native_state_verified":false,
        "semantic_complete":false,"resolved_runtime_calls":0,
        "verification":"historical saved native pair checkpoints; static producer-consumer dependencies are conditional; no GUID-only or dispatch candidate traversal"})
}

pub(crate) fn dependency_closure(
    output: &str,
    progress: &Progress,
    roots: &[String],
    services: bool,
) -> Result<Value, EngineError> {
    let evidence = ClosureEvidence::parse(output, services)?;
    let (scope, paths) = evidence.scope_paths(progress)?;
    evidence.validate_summary(&paths, progress, services)?;
    let roots = confirmed_closure_roots(roots, &paths)?;
    let traversal = traversed_closure(&evidence, roots, services);
    let mut result = closure_payload(&evidence, scope, paths.len(), traversal, services);
    result["service_evidence_incomplete"] = json!(progress.service_evidence_incomplete);
    if progress.service_evidence_incomplete {
        result["complete_for_recorded_graph"] = json!(false);
    }
    Ok(result)
}

#[cfg(test)]
mod planner_tests {
    use super::*;

    fn closure_pair_rows(hash: &str) -> Vec<Value> {
        let mut rows = Vec::new();
        for (a, b, imports, services, guid, dispatch) in [
            ("/a", "/b", 1, 0, 0, 0),
            ("/b", "/c", 0, 1, 0, 0),
            ("/c", "/a", 1, 0, 0, 0),
            ("/a", "/d", 0, 0, 1, 1),
        ] {
            rows.push(json!({"event":"guid_candidate_pair_verified",
                "kind":"candidate_guid_match","source":a,"target":b,
                "native_import_binding_count":imports,"relation_count":guid,
                "dispatch_relation_count":dispatch,"relation_sha256":hash}));
            rows.push(json!({"event":"service_dependency_pair_verified",
                "kind":"static_service_dependency","source":a,"target":b,
                "relation_count":services,"dispatch_relation_count":0,
                "interface_candidate_count":0,"relation_sha256":hash,
                "resolved_calls":0}));
        }
        rows
    }

    fn closure_fixture_progress(hash: String) -> Progress {
        Progress {
            total: 4,
            verified: 4,
            inventory_sha256: Some(hash),
            guid_candidate_pairs: 4,
            native_import_bindings: 2,
            static_service_dependencies: 1,
            guid_candidate_relations: 1,
            dispatch_relations: 1,
            ..Default::default()
        }
    }

    fn closure_fixture() -> (String, Progress, Vec<Value>) {
        let hash = "a".repeat(64);
        let programs = ["/a", "/b", "/c", "/d"]
            .iter()
            .map(|path| json!({"path":path}))
            .collect::<Vec<_>>();
        let mut rows = vec![json!({"event":"inventory",
            "inventory_sha256":hash,"scope_sha256":hash,"programs":programs})];
        rows.extend(closure_pair_rows(&hash));
        rows.push(json!({"event":"guid_candidate_summary",
            "complete":true,"pairs":4,"dispatch_incomplete":false,
            "service_evidence_incomplete":false,"resolved_calls":0}));
        let progress = closure_fixture_progress(hash);
        let output = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        (output, progress, rows)
    }

    fn assert_closure_rejects_bad_evidence(output: &str, progress: &Progress, rows: &[Value]) {
        let mut incomplete = progress.clone();
        incomplete.service_evidence_incomplete = true;
        assert!(dependency_closure(output, &incomplete, &["/a".into()], true).is_err());
        assert!(dependency_closure(output, progress, &["/absent".into()], true).is_err());
        let duplicate = format!("{output}\n{}", rows[1]);
        assert!(dependency_closure(&duplicate, progress, &["/a".into()], true).is_err());
    }

    #[test]
    fn closure_traverses_cycles_and_conditional_dependencies_but_not_guid_only() {
        let (output, progress, rows) = closure_fixture();
        let result = dependency_closure(&output, &progress, &["/a".into()], true).unwrap();
        assert_eq!(result["native_import_paths"], json!(["/a", "/b"]));
        assert_eq!(result["dependency_paths"], json!(["/a", "/b", "/c"]));
        assert_eq!(result["conditional_service_paths"], json!(["/c"]));
        assert_eq!(result["guid_candidates_excluded"], 1);
        assert_eq!(result["dispatch_candidates_excluded"], 1);
        assert_closure_rejects_bad_evidence(&output, &progress, &rows);
    }

    #[test]
    fn consistent_warning_receipts_allow_only_a_partial_view() {
        let (_, mut progress, mut rows) = closure_fixture();
        progress.service_evidence_incomplete = true;
        rows.last_mut().unwrap()["service_evidence_incomplete"] = json!(true);
        let output = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let result = dependency_closure(&output, &progress, &["/a".into()], true).unwrap();
        assert_eq!(result["dependency_paths"], json!(["/a", "/b", "/c"]));
        assert_eq!(result["complete_for_recorded_graph"], false);
        progress.guid_candidate_incomplete = true;
        assert!(dependency_closure(&output, &progress, &["/a".into()], true).is_err());
    }

    #[test]
    fn refresh_retains_incoming_outgoing_and_prior_pairs_once() {
        let mut plan = PairPlan::new(72).unwrap();
        for (a, b) in [(0, 70), (70, 0), (2, 3), (1, 70), (70, 1), (70, 1)] {
            plan.insert(a, b);
        }
        let mut changed = [0; WORDS];
        mark(&mut changed, 70);
        plan.retain_incident(&changed);
        assert_eq!(
            plan.pairs().collect::<Vec<_>>(),
            vec![(0, 70), (1, 70), (70, 0), (70, 1)]
        );
    }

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
