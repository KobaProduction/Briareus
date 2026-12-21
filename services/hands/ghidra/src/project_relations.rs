//! Ghidra MCP owns graph planning, updates and saved proof generation.
//! This adapter routes scoped requests and reads historical dependency proofs.
mod batch;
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

type Parameter = (&'static str, &'static str, &'static str);
type Contract = (&'static str, &'static str, &'static [Parameter]);

const GUID_RELATION_CONTRACTS: &[Contract] = &[(
    batch::ROUTE,
    "POST",
    &[
        ("scope_sha256", "string", "body"),
        ("request_json", "string", "body"),
    ],
)];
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
                || count.as_u64().is_none()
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

pub(crate) fn service_review_reason(result: &Value) -> &str {
    if result["bounded"] == true {
        match result["limit_reason"].as_str() {
            Some(
                reason @ ("service_item_limit"
                | "service_function_limit"
                | "service_time_limit"
                | "service_output_limit"),
            ) => reason,
            _ if result["diagnostics"]["service_output_limit"]
                .as_u64()
                .unwrap_or(0)
                > 0 =>
            {
                "service_output_limit"
            }
            _ => "service_limit_unspecified",
        }
    } else if result["decompile_failures"].as_u64().unwrap_or(0) > 0 {
        "service_decompile_failed"
    } else {
        "service_evidence_incomplete"
    }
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
        "path":target.path,"name":target.name,"bounded":result["bounded"],
        "reason":service_review_reason(result),
        "address":result["first_failed_entry"].as_str().filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains(char::is_control)),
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

struct ScanTarget<'a> {
    path: &'a String,
    name: &'a str,
    scope: &'a str,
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
        "path":target.path,"name":target.name,"reason":"confirmed native rejection"}),
    )
}

async fn service_manifest(
    lease: &mut ProjectLease<'_>,
    options: &LinkOptions<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<BTreeMap<String, String>, EngineError> {
    let mut digests = BTreeMap::new();
    if !options.services() {
        return Ok(digests);
    }
    for path in options.paths {
        if *options.cancel.borrow() {
            break;
        }
        progress.current_program = Some(path.clone());
        let name = open(lease, path).await?;
        let target = ScanTarget {
            path,
            name: &name,
            scope: options.scope,
        };
        match collect_services(lease, &target, progress, checkpoint).await {
            Ok(Some(digest)) => {
                digests.insert(path.clone(), digest);
            }
            Ok(None) => progress.service_evidence_incomplete = true,
            Err(EngineError::Rejected(_) | EngineError::CallerRejected(_)) if lease.confirmed() => {
                rejected_service_evidence(lease, &target, progress, checkpoint).await?;
            }
            Err(error) => return Err(error),
        }
        close(lease, path).await?;
    }
    Ok(digests)
}

pub(crate) async fn link_scope(
    lease: &mut ProjectLease<'_>,
    options: LinkOptions<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let digests = service_manifest(lease, &options, progress, checkpoint).await?;
    if *options.cancel.borrow() {
        return Ok(false);
    }
    progress.stage = "guid_inventory".into();
    progress.current_program = None;
    if !options.refresh.is_empty() {
        checkpoint(
            progress,
            json!({"event":"incident_link_refresh","paths":options.refresh,
            "scope_sha256":options.scope,"full_graph":false}),
        )?;
    }
    batch::run(lease, &options, &digests, progress, checkpoint).await
}

/// Traverse only evidence-backed directed module dependencies. GUID matches
/// and DEPEX/ordering candidates are not proof of a mandatory dependency.
/// No second graph store: this is a transient projection of verified native
/// pair checkpoints, not current native state or runtime call resolution.
#[derive(Default)]
struct ClosureEvidence {
    native: Option<NativeProofs>,
    inventory: Option<Value>,
    summary: Option<Value>,
    imports: BTreeMap<(String, String), u64>,
    dependencies: BTreeMap<(String, String), u64>,
    guid_count: u64,
    dispatch_count: u64,
    interfaces: u64,
}

struct NativeProofs {
    scope: String,
    paths: Vec<String>,
    pairs: usize,
    rows: Vec<batch::Receipt>,
}

fn plan_cardinality(plan: &Value, size: usize) -> Result<usize, EngineError> {
    if !(1..=MAX_PROGRAMS).contains(&size) {
        return Err(EngineError::InvalidResponse);
    }
    plan["pairs"]
        .as_u64()
        .filter(|n| *n <= (size * (size - 1)) as u64)
        .map(|n| n as usize)
        .ok_or(EngineError::InvalidResponse)
}

impl NativeProofs {
    fn new(inventory: &Value, plan: &Value) -> Result<Self, EngineError> {
        let scope = scope_identity(inventory)?.to_owned();
        let paths = scope_inventory_paths(inventory)?
            .into_iter()
            .collect::<Vec<_>>();
        // Plan cardinality is bounded by the scoped inventory. A per-map
        // relation limit only applies to one legacy source/target pair.
        let pairs = plan_cardinality(plan, paths.len())?;
        if plan["scope_sha256"] != scope {
            return Err(EngineError::InvalidResponse);
        }
        Ok(Self {
            scope,
            paths,
            pairs,
            rows: Vec::new(),
        })
    }

    fn push(&mut self, record: Value, services: bool) -> Result<(), EngineError> {
        let previous = self.rows.last().map(|r| r.source);
        let row = batch::Receipt::parse(record, self.paths.len(), &self.scope, previous)?;
        if !services && row.edges.iter().any(|e| e.2 >= 0) {
            return Err(EngineError::InvalidResponse);
        }
        self.rows.push(row);
        Ok(())
    }

    fn matches(&self, p: &Progress, services: bool) -> bool {
        let mut totals = Progress::default();
        for row in &self.rows {
            if services && !p.service_evidence_incomplete && row.edges.iter().any(|e| e.2 < 0) {
                return false;
            }
            row.account(&mut totals);
        }
        totals.guid_candidate_pairs == self.pairs
            && self.pairs == p.guid_candidate_pairs
            && totals.native_import_bindings == p.native_import_bindings
            && totals.static_service_dependencies == p.static_service_dependencies
            && totals.guid_candidate_relations == p.guid_candidate_relations
            && totals.dispatch_relations == p.dispatch_relations
            && totals.interface_method_candidates == p.interface_method_candidates
    }

    fn add_edges<'a>(
        &'a self,
        adjacency: &mut BTreeMap<&'a str, BTreeSet<&'a str>>,
        services: bool,
    ) {
        for row in &self.rows {
            for &(i, imports, dependencies) in &row.edges {
                if imports > 0 || (services && dependencies > 0) {
                    adjacency
                        .entry(&self.paths[row.source])
                        .or_default()
                        .insert(&self.paths[i]);
                }
            }
        }
    }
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

fn legacy_pair_count(record: &Value, field: &str) -> Result<u64, EngineError> {
    record[field]
        .as_u64()
        .filter(|n| *n <= 4096)
        .ok_or(EngineError::InvalidResponse)
}

fn optional_legacy_pair_count(record: &Value, field: &str) -> Result<u64, EngineError> {
    if record[field].is_null() {
        Ok(0)
    } else {
        legacy_pair_count(record, field)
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
            Some("guid_candidate_plan") if record["receipts"] == "native_source_v1" => {
                if self.native.is_some()
                    || !self.imports.is_empty()
                    || !self.dependencies.is_empty()
                {
                    return Err(EngineError::InvalidResponse);
                }
                self.native = Some(NativeProofs::new(
                    self.inventory
                        .as_ref()
                        .ok_or(EngineError::InvalidResponse)?,
                    &record,
                )?);
            }
            Some("firmware_source_verified") => {
                let native = self.native.as_mut().ok_or(EngineError::InvalidResponse)?;
                native.push(record, services)?;
                let row = native.rows.last().ok_or(EngineError::InvalidResponse)?;
                self.guid_count += u64::from(row.relation_count);
                self.dispatch_count += u64::from(row.dispatch_relation_count);
                self.interfaces += u64::from(row.interface_candidate_count);
            }
            Some("guid_candidate_pair_verified" | "service_dependency_pair_verified")
                if self.native.is_some() =>
            {
                return Err(EngineError::InvalidResponse);
            }
            Some("guid_candidate_pair_verified") => self.accept_guid(&record)?,
            Some("service_dependency_pair_verified") => self.accept_service(&record, services)?,
            _ => {}
        }
        Ok(())
    }

    fn accept_guid(&mut self, record: &Value) -> Result<(), EngineError> {
        let pair = closure_pair(record)?;
        let imports = legacy_pair_count(record, "native_import_binding_count")?;
        if record["kind"] != "candidate_guid_match" || self.imports.insert(pair, imports).is_some()
        {
            return Err(EngineError::InvalidResponse);
        }
        self.guid_count += legacy_pair_count(record, "relation_count")?;
        self.dispatch_count += legacy_pair_count(record, "dispatch_relation_count")?;
        Ok(())
    }

    fn accept_service(&mut self, record: &Value, services: bool) -> Result<(), EngineError> {
        let pair = closure_pair(record)?;
        let count = legacy_pair_count(record, "relation_count")?;
        if !services
            || record["kind"] != "static_service_dependency"
            || record["resolved_calls"] != 0
            || self.dependencies.insert(pair, count).is_some()
        {
            return Err(EngineError::InvalidResponse);
        }
        self.dispatch_count += optional_legacy_pair_count(record, "dispatch_relation_count")?;
        self.interfaces += optional_legacy_pair_count(record, "interface_candidate_count")?;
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
            || summary["pairs"] != json!(progress.guid_candidate_pairs)
            || !match &self.native {
                Some(native) => native.matches(progress, services),
                None => summary_pairing(self, paths, services) && summary_counts(self, progress),
            }
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok(())
    }

    fn walk(&self, roots: &BTreeSet<String>, with_services: bool) -> BTreeSet<String> {
        let mut reached = roots.clone();
        let mut pending = roots.iter().cloned().collect::<Vec<_>>();
        let mut adjacency = BTreeMap::<&str, BTreeSet<&str>>::new();
        if let Some(native) = &self.native {
            native.add_edges(&mut adjacency, with_services);
        }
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

    #[test]
    fn service_counts_do_not_inherit_the_old_native_scan_cutoff() {
        let counts = json!({"unsupported_or_untyped_call":250_001});
        let result = service_diagnostics(&json!({"diagnostics":counts})).unwrap();
        assert_eq!(result, counts);
        for bad in [json!(-1), json!(1.5), json!("100")] {
            assert!(service_diagnostics(&json!({"diagnostics":{"calls":bad}})).is_err());
        }
    }

    #[test]
    fn incomplete_service_review_keeps_provenance_without_guessing_legacy_limits() {
        let path = "/program".to_string();
        let target = ScanTarget {
            path: &path,
            name: "test-module",
            scope: "scope",
        };
        let mut row = Value::Null;
        let failure = json!({"decompile_failures":1,"first_failed_entry":"ram:001000"});
        incomplete_service_record(
            &failure,
            json!({}),
            &target,
            &Progress::default(),
            &mut |_, event| {
                row = event;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(row["name"], "test-module");
        assert_eq!(row["address"], "ram:001000");
        assert_eq!(row["reason"], "service_decompile_failed");
        for (limit, expected) in [
            (Value::Null, "service_limit_unspecified"),
            (json!("service_time_limit"), "service_time_limit"),
        ] {
            assert_eq!(
                service_review_reason(&json!({"bounded":true,"limit_reason":limit})),
                expected
            );
        }
    }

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
}
