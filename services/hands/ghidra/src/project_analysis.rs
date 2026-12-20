//! Bounded, project-owned analysis sweep. Native analysis flags are evidence of
//! a reported pass, not evidence that every function was recovered.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use crate::{
    dispatch::NativeRequest,
    engine::{Arguments, EngineError, NativeSchema},
    project_export,
    projects::ProjectLease,
    transfer::Transfers,
};

const MAX_PATH: usize = 1024;
pub(crate) const MAX_PROGRAMS: usize = 512;
const MAX_FOLDERS: usize = 1024;
const MAX_FILES: usize = 4096;
const MAX_RECOVERY_ROUNDS: usize = 8;
const METADATA_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectAnalysisJob {
    pub job_id: String,
    pub project_id: String,
    #[serde(default = "root_folder")]
    pub folder: String,
    #[serde(default = "default_max_programs")]
    pub max_programs: usize,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub export_c: bool,
    #[serde(default)]
    pub recover_direct_calls: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub recover_functions: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub apply_uefi_types: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub discover_uefi_guids: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub propagate_uefi_tables: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub link_guid_candidates: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub link_service_evidence: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub reanalyze: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub program_paths: Vec<String>,
    /// Saved scope only. Re-index current evidence but refresh only edges
    /// touching an explicitly selected endpoint, in either direction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refresh_link_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_scope_sha256: Option<String>,
    /// Confirmed earlier relation job used to select a historical directed closure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_roots: Vec<String>,
    #[serde(default, skip_serializing_if = "disabled")]
    pub include_conditional_dependencies: bool,
    #[serde(default)]
    pub resume_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_existing_folder: Option<String>,
    #[serde(default, skip_serializing_if = "disabled")]
    pub repair_compact_pe_mappings: bool,
}

fn disabled(value: &bool) -> bool {
    !*value
}

fn root_folder() -> String {
    "/".into()
}
fn default_max_programs() -> usize {
    MAX_PROGRAMS
}
fn default_timeout() -> u64 {
    300
}

impl ProjectAnalysisJob {
    fn firmware_selection_valid(&self) -> bool {
        let selection = match (&self.firmware_workspace_path, &self.firmware_sha256) {
            (None, None) => self.firmware_existing_folder.is_none(),
            (Some(path), Some(sha)) => self.firmware_source_valid(path, sha),
            _ => false,
        };
        selection && (!self.repair_compact_pe_mappings || self.firmware_existing_folder.is_some())
    }

    fn firmware_source_valid(&self, path: &str, digest: &str) -> bool {
        !path.trim().is_empty()
            && path.len() <= 4096
            && crate::firmware_job::valid_sha(digest)
            && self
                .firmware_existing_folder
                .as_deref()
                .is_none_or(valid_path)
            && self.folder == "/"
            && self.program_paths.is_empty()
    }

    fn analysis_options_valid(&self) -> bool {
        valid_path(&self.folder)
            && (1..=MAX_PROGRAMS).contains(&self.max_programs)
            && (1..=1800).contains(&self.timeout_seconds)
            && (!self.link_service_evidence || self.link_guid_candidates)
            && (!(self.discover_uefi_guids || self.propagate_uefi_tables) || self.apply_uefi_types)
    }

    fn paths_valid(&self, paths: &[String]) -> bool {
        let unique = paths.iter().collect::<BTreeSet<_>>().len() == paths.len();
        let scoped = paths.iter().all(|path| {
            valid_path(path)
                && path != "/"
                && (self.folder == "/" || path.starts_with(&format!("{}/", self.folder)))
        });
        unique && scoped && paths.len() <= self.max_programs
    }

    fn dependency_selection_valid(&self) -> bool {
        let selected = self.dependency_job_id.is_some();
        let disjoint = !selected
            || (self.program_paths.is_empty()
                && self.firmware_workspace_path.is_none()
                && self.firmware_existing_folder.is_none()
                && !self.repair_compact_pe_mappings);
        selected != self.dependency_roots.is_empty()
            && (!self.include_conditional_dependencies || selected)
            && disjoint
            && self
                .dependency_job_id
                .as_ref()
                .is_none_or(|id| Uuid::parse_str(id).is_ok())
    }

    fn resume_selection_valid(&self) -> bool {
        self.resume_from
            .as_ref()
            .is_none_or(|id| self.export_c && Uuid::parse_str(id).is_ok())
    }

    fn refresh_valid(&self) -> bool {
        if self.refresh_link_paths.is_empty() {
            return self.refresh_scope_sha256.is_none();
        }
        self.link_guid_candidates
            && self.paths_valid(&self.refresh_link_paths)
            && self
                .refresh_scope_sha256
                .as_deref()
                .is_some_and(crate::firmware_job::valid_sha)
            && self.firmware_workspace_path.is_none()
            && self.dependency_job_id.is_none()
            && self.resume_from.is_none()
            && !self.reanalyze
            && !self.export_c
            && !self.recover_direct_calls
            && !self.recover_functions
            && !self.apply_uefi_types
    }

    pub(crate) fn validate(&self) -> Result<(), EngineError> {
        if self.firmware_selection_valid()
            && self.refresh_valid()
            && self.analysis_options_valid()
            && self.dependency_selection_valid()
            && self.paths_valid(&self.dependency_roots)
            && self.paths_valid(&self.program_paths)
            && self.resume_selection_valid()
        {
            Ok(())
        } else {
            Err(EngineError::Invalid(
                "invalid project folder, program limit or analysis timeout",
            ))
        }
    }
}

fn valid_component(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

pub(crate) fn valid_path(path: &str) -> bool {
    path.len() <= MAX_PATH
        && path.starts_with('/')
        && (path == "/" || path[1..].split('/').all(valid_component))
}

fn child(folder: &str, name: &str) -> Result<String, EngineError> {
    if !valid_component(name) {
        return Err(EngineError::InvalidResponse);
    }
    let path = format!("{}/{}", folder.trim_end_matches('/'), name);
    if !valid_path(&path) {
        return Err(EngineError::InvalidResponse);
    }
    Ok(path)
}

// Do not advertise a sweep against a backend with different native semantics.
type NativeParameter = (&'static str, &'static str, &'static str);
type NativeContract = (&'static str, &'static str, &'static [NativeParameter]);
const ANALYSIS_ROUTES: &[NativeContract] = &[
    (
        "/list_project_files",
        "GET",
        &[("folder", "string", "query")],
    ),
    ("/list_open_programs", "GET", &[]),
    (
        "/open_program",
        "GET",
        &[
            ("path", "string", "query"),
            ("auto_analyze", "boolean", "query"),
        ],
    ),
    ("/analysis_status", "GET", &[("program", "string", "query")]),
    ("/run_analysis", "POST", &[("program", "string", "query")]),
    ("/save_program", "GET", &[("program", "string", "query")]),
    (
        "/get_current_program_info",
        "GET",
        &[("program", "string", "query")],
    ),
    (
        "/list_functions_enhanced",
        "GET",
        &[
            ("offset", "integer", "query"),
            ("limit", "integer", "query"),
            ("program", "string", "query"),
        ],
    ),
    (
        "/close_program",
        "POST",
        &[("name", "string", "body"), ("save", "boolean", "body")],
    ),
];

fn matches_analysis_route(schema: &NativeSchema, contract: NativeContract) -> bool {
    let (path, method, params) = contract;
    let found = schema
        .tools
        .iter()
        .filter(|tool| tool.path == path)
        .collect::<Vec<_>>();
    matches!(found.as_slice(),[tool] if tool.method==method && tool.params.len()==params.len()
        && params.iter().all(|(name,kind,source)|tool.params.iter().any(|param|
            param.name==*name && param.kind==*kind && param.source==*source)))
}

pub(crate) fn available(schema: &NativeSchema) -> bool {
    ANALYSIS_ROUTES
        .iter()
        .copied()
        .all(|contract| matches_analysis_route(schema, contract))
}

#[derive(Clone, Debug, Serialize)]
struct ProgramFile {
    path: String,
    version: i64,
    read_only: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Progress {
    pub(crate) total: usize,
    pub(crate) verified: usize,
    pub(crate) failed: usize,
    pub(crate) skipped: usize,
    pub(crate) non_program_files: usize,
    pub(crate) inventory_sha256: Option<String>,
    pub(crate) current_program: Option<String>,
    pub(crate) stage: String,
    #[serde(default)]
    pub(crate) firmware_total: usize,
    #[serde(default)]
    pub(crate) firmware_imported: usize,
    #[serde(default)]
    pub(crate) firmware_failed: usize,
    #[serde(default)]
    pub(crate) firmware_reused: usize,
    #[serde(default)]
    pub(crate) firmware_bound_existing: usize,
    #[serde(default)]
    pub(crate) firmware_provenance_changed: usize,
    #[serde(default)]
    pub(crate) firmware_mapping_unavailable: usize,
    #[serde(default)]
    pub(crate) firmware_mapping_repaired: usize,
    #[serde(default)]
    pub(crate) export_complete: usize,
    #[serde(default)]
    pub(crate) export_incomplete: usize,
    #[serde(default)]
    pub(crate) reused: usize,
    #[serde(default)]
    pub(crate) functions_succeeded: u64,
    #[serde(default)]
    pub(crate) functions_reused: u64,
    #[serde(default)]
    pub(crate) functions_unknown: u64,
    #[serde(default)]
    pub(crate) functions_failed: u64,
    #[serde(default)]
    pub(crate) functions_not_attempted: u64,
    #[serde(default)]
    pub(crate) external_without_local_body: u64,
    #[serde(default)]
    pub(crate) export_bytes: u64,
    #[serde(default)]
    pub(crate) recovered_functions: u64,
    #[serde(default)]
    pub(crate) recovery_decoded_entries: u64,
    #[serde(default)]
    pub(crate) recovery_incomplete: usize,
    #[serde(default)]
    pub(crate) uefi_typing_verified: usize,
    #[serde(default)]
    pub(crate) uefi_typing_changed: usize,
    #[serde(default)]
    pub(crate) uefi_typing_incomplete: usize,
    #[serde(default)]
    pub(crate) guid_discovery_verified: usize,
    #[serde(default)]
    pub(crate) uefi_table_verified: usize,
    #[serde(default)]
    pub(crate) uefi_table_incomplete: usize,
    #[serde(default)]
    pub(crate) uefi_table_created: u64,
    #[serde(default)]
    pub(crate) guid_discovery_incomplete: usize,
    #[serde(default)]
    pub(crate) guid_discovery_typed: u64,
    #[serde(default)]
    pub(crate) guid_discovery_created: u64,
    #[serde(default)]
    pub(crate) guid_discovery_blocked: u64,
    #[serde(default)]
    pub(crate) guid_candidate_pairs: usize,
    #[serde(default)]
    pub(crate) link_batches: usize,
    #[serde(default)]
    pub(crate) link_workers_peak: u64,
    #[serde(default)]
    pub(crate) guid_candidate_relations: u64,
    #[serde(default)]
    pub(crate) native_import_bindings: u64,
    #[serde(default)]
    pub(crate) static_service_observations: u64,
    #[serde(default)]
    pub(crate) static_service_dependencies: u64,
    #[serde(default)]
    pub(crate) dispatch_relations: u64,
    #[serde(default)]
    pub(crate) interface_method_candidates: u64,
    #[serde(default)]
    pub(crate) dispatch_incomplete: bool,
    #[serde(default)]
    pub(crate) service_evidence_incomplete: bool,
    #[serde(default)]
    pub(crate) guid_candidate_incomplete: bool,
}

pub(crate) fn recovery_available(schema: &NativeSchema) -> bool {
    recovery_contract(schema, "/recover_direct_call_functions")
}

pub(crate) fn evidenced_recovery_available(schema: &NativeSchema) -> bool {
    recovery_contract(schema, "/recover_evidenced_functions")
}

pub(crate) fn uefi_typing_available(schema: &NativeSchema) -> bool {
    verify_only_contract(schema, "/apply_firmware_uefi_types")
}
pub(crate) fn guid_discovery_available(schema: &NativeSchema) -> bool {
    uefi_typing_available(schema) && verify_only_contract(schema, "/discover_firmware_guids")
}
pub(crate) fn table_propagation_available(schema: &NativeSchema) -> bool {
    uefi_typing_available(schema) && verify_only_contract(schema, "/propagate_firmware_table_types")
}
fn verify_only_contract(schema: &NativeSchema, endpoint: &str) -> bool {
    let found: Vec<_> = schema.tools.iter().filter(|t| t.path == endpoint).collect();
    matches!(found.as_slice(), [t] if t.method == "POST" && t.params.len()==2 &&
        [("program","string","query"),("verify_only","boolean","body")].iter()
            .all(|(name,kind,source)|t.params.iter().any(|p|p.name==*name && p.kind==*kind && p.source==*source)))
}

#[derive(Clone, Copy)]
enum CandidateKind {
    Guid,
    Table,
}

impl CandidateKind {
    fn endpoint(self) -> &'static str {
        match self {
            Self::Guid => "/discover_firmware_guids",
            Self::Table => "/propagate_firmware_table_types",
        }
    }

    fn max_count(self) -> u64 {
        match self {
            Self::Guid => 2048,
            Self::Table => 128,
        }
    }
}

struct CandidateRequest<'a> {
    path: &'a str,
    name: &'a str,
    verify_only: bool,
    timeout: u64,
    kind: CandidateKind,
}

struct CandidateCounts {
    total: u64,
    typed: u64,
    blocked: u64,
    eligible: u64,
    created: u64,
}

impl CandidateCounts {
    fn read(value: &Value, kind: CandidateKind) -> Result<Self, EngineError> {
        let number = |key: &str| {
            value[key]
                .as_u64()
                .filter(|number| *number <= kind.max_count())
                .ok_or(EngineError::InvalidResponse)
        };
        Ok(Self {
            total: number("candidate_count")?,
            typed: number("typed_count")?,
            blocked: number("blocked_count")?,
            eligible: number("eligible_count")?,
            created: number("created_count")?,
        })
    }

    fn valid(&self, value: &Value, verify_only: bool) -> bool {
        self.typed + self.blocked + self.eligible == self.total
            && self.created <= self.typed
            && value["changed"] == json!(self.created > 0)
            && (!verify_only || self.created == 0)
            && (verify_only || self.eligible == 0)
            && value["complete"] == json!(self.blocked == 0 && self.eligible == 0)
    }
}

fn semantic_base(value: &Value, input: &CandidateRequest<'_>) -> bool {
    value["success"] == true
        && value["path"] == input.path
        && value["program"] == input.name
        && value["verify_only"] == input.verify_only
        && value["complete"].as_bool().is_some()
        && value["changed"].as_bool().is_some()
}

fn semantic_unavailable(value: &Value) -> bool {
    value["complete"] == false
        && value["changed"] == false
        && value["reason"]
            .as_str()
            .is_some_and(|text| !text.is_empty() && text.len() <= 1024)
        && (value.get("bounded").is_none() || value["bounded"] == true)
        && value
            .get("candidate_count")
            .is_none_or(|count| count.as_u64().is_some_and(|number| number <= 2048))
}

fn semantic_kind_evidence(value: &Value, kind: CandidateKind) -> bool {
    match kind {
        CandidateKind::Table => {
            value["runtime_verified"] == false
                && value["evidence_kind"] == "native_entry_ssa_table_pointer"
        }
        CandidateKind::Guid => {
            value["bounded"] == false
                && value["resolved_calls"] == 0
                && value["evidence_kind"] == "known_guid_bytes_with_native_data_reference"
                && value["database_sha256"]
                    .as_str()
                    .is_some_and(crate::firmware_job::valid_sha)
        }
    }
}

fn semantic_samples(value: &Value, total: u64) -> bool {
    value["samples"].as_array().is_some_and(|rows| {
        rows.len() <= 16
            && (rows.len() as u64) <= total
            && rows
                .iter()
                .all(|row| row.is_object() && row.to_string().len() <= 2048)
    })
}

fn verified_candidate_evidence(
    value: &Value,
    input: &CandidateRequest<'_>,
) -> Result<(), EngineError> {
    let counts = CandidateCounts::read(value, input.kind)?;
    if !counts.valid(value, input.verify_only)
        || !semantic_kind_evidence(value, input.kind)
        || !value["evidence_sha256"]
            .as_str()
            .is_some_and(crate::firmware_job::valid_sha)
        || !semantic_samples(value, counts.total)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

async fn native_candidates(
    lease: &mut ProjectLease<'_>,
    input: &CandidateRequest<'_>,
) -> Result<Value, EngineError> {
    request(
        lease,
        NativeRequest::scoped(
            Method::POST,
            input.kind.endpoint(),
            &[("program", input.path)],
            Some(Arguments::from_iter([(
                "verify_only".into(),
                json!(input.verify_only),
            )])),
            Duration::from_secs(input.timeout),
        ),
    )
    .await
}

async fn semantic_candidates(
    lease: &mut ProjectLease<'_>,
    input: CandidateRequest<'_>,
) -> Result<Value, EngineError> {
    let value = native_candidates(lease, &input).await?;
    validate_candidates(value, input)
}

fn validate_candidates(
    mut value: Value,
    input: CandidateRequest<'_>,
) -> Result<Value, EngineError> {
    if !semantic_base(&value, &input) {
        return Err(EngineError::InvalidResponse);
    }
    if value.get("evidence_sha256").is_none() {
        if semantic_unavailable(&value) {
            return Ok(value);
        }
        return Err(EngineError::InvalidResponse);
    }
    verified_candidate_evidence(&value, &input)?;
    // Keep all bounded blockers for manual review. A successful stage only
    // needs its first example. The signed evidence digest is unchanged.
    let rows = value["samples"].as_array_mut().expect("verified array");
    if rows.iter().any(|r| r["state"] == "blocked") {
        rows.retain(|r| r["state"] == "blocked");
    } else {
        rows.truncate(1);
    }
    Ok(value)
}

struct CandidateVerification<'a> {
    path: &'a str,
    name: &'a str,
    prior: &'a Value,
    timeout: u64,
    kind: CandidateKind,
}

const SEMANTIC_EVIDENCE_KEYS: &[&str] = &[
    "evidence_sha256",
    "database_sha256",
    "candidate_count",
    "typed_count",
    "blocked_count",
    "eligible_count",
    "complete",
];

fn same_semantic_evidence(value: &Value, prior: &Value) -> bool {
    SEMANTIC_EVIDENCE_KEYS
        .iter()
        .all(|key| value[*key] == prior[*key])
}

fn changed_semantic_evidence(kind: CandidateKind) -> EngineError {
    EngineError::Rejected(match kind {
        CandidateKind::Table => {
            "Native table evidence changed after save/reopen; open program preserved".into()
        }
        CandidateKind::Guid => {
            "Native GUID evidence changed after save/reopen; open program preserved".into()
        }
    })
}

async fn verify_semantic_candidates(
    lease: &mut ProjectLease<'_>,
    input: CandidateVerification<'_>,
) -> Result<(), EngineError> {
    if input.prior.get("evidence_sha256").is_none() {
        return Ok(());
    }
    let value = semantic_candidates(
        lease,
        CandidateRequest {
            path: input.path,
            name: input.name,
            verify_only: true,
            timeout: input.timeout,
            kind: input.kind,
        },
    )
    .await?;
    if !same_semantic_evidence(&value, input.prior) {
        return Err(changed_semantic_evidence(input.kind));
    }
    Ok(())
}

async fn verify_guid_discovery(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    prior: &Value,
    timeout: u64,
) -> Result<(), EngineError> {
    verify_semantic_candidates(
        lease,
        CandidateVerification {
            path,
            name,
            prior,
            timeout,
            kind: CandidateKind::Guid,
        },
    )
    .await
}

fn confirmed_uefi_signature(value: &Value) -> bool {
    value["entry_abi_verified"] == true
        && value["service_call_abi_verified"] == false
        && value["signature_sha256"]
            .as_str()
            .is_some_and(crate::firmware_job::valid_sha)
        && value["evidence"].is_object()
}

fn typed_uefi_state(value: &Value, verify_only: bool) -> bool {
    let Some(state) = value["state"].as_str() else {
        return false;
    };
    let Some(changed) = value["changed"].as_bool() else {
        return false;
    };
    if verify_only {
        state == "verified" && !changed
    } else {
        (state == "applied" && changed) || (state == "already_typed" && !changed)
    }
}

fn valid_uefi_receipt(value: &Value, verify_only: bool) -> bool {
    match (
        value["complete"].as_bool(),
        value["state"].as_str(),
        value["changed"].as_bool(),
    ) {
        (Some(false), Some("unresolved"), Some(false)) => value["reason"]
            .as_str()
            .is_some_and(|text| !text.is_empty() && text.len() <= 1024),
        (Some(true), Some(_), Some(_)) => {
            typed_uefi_state(value, verify_only) && confirmed_uefi_signature(value)
        }
        _ => false,
    }
}

fn uefi_response_identity(value: &Value, path: &str, name: &str, verify_only: bool) -> bool {
    value["success"] == true
        && value["path"] == path
        && value["program"] == name
        && value["verify_only"] == verify_only
        && value["changed"].as_bool().is_some()
}

fn native_uefi_typing_request(
    path: &str,
    verify_only: bool,
    timeout_seconds: u64,
) -> NativeRequest {
    NativeRequest::scoped(
        Method::POST,
        "/apply_firmware_uefi_types",
        &[("program", path)],
        Some(Arguments::from_iter([(
            "verify_only".into(),
            json!(verify_only),
        )])),
        Duration::from_secs(timeout_seconds),
    )
}

async fn uefi_typing(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    verify_only: bool,
    timeout_seconds: u64,
) -> Result<Value, EngineError> {
    let value = request(
        lease,
        native_uefi_typing_request(path, verify_only, timeout_seconds),
    )
    .await?;
    validate_typing(value, path, name, verify_only)
}

fn validate_typing(
    value: Value,
    path: &str,
    name: &str,
    verify_only: bool,
) -> Result<Value, EngineError> {
    if !uefi_response_identity(&value, path, name, verify_only)
        || !valid_uefi_receipt(&value, verify_only)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(value)
}

async fn verify_uefi_typing(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    prior: &Value,
    timeout: u64,
) -> Result<(), EngineError> {
    if prior["complete"] == true {
        let v = uefi_typing(lease, path, name, true, timeout).await?;
        if v["complete"] != true || v["signature_sha256"] != prior["signature_sha256"] {
            return Err(EngineError::Rejected(
                "Native UEFI signature changed after save/reopen; open program preserved".into(),
            ));
        }
    }
    Ok(())
}

fn recovery_contract(schema: &NativeSchema, endpoint: &str) -> bool {
    let found: Vec<_> = schema.tools.iter().filter(|t| t.path == endpoint).collect();
    let params = [
        ("dry_run", "boolean", "body"),
        ("max_candidates", "integer", "body"),
        ("max_passes", "integer", "body"),
        ("program", "string", "query"),
    ];
    matches!(found.as_slice(), [t] if t.method=="POST" && t.params.len()==params.len()
        && params.iter().all(|(name,kind,source)|t.params.iter().any(|p|
            p.name==*name && p.kind==*kind && p.source==*source)))
}

pub(crate) async fn get(
    lease: &mut ProjectLease<'_>,
    path: &str,
    query: &[(&str, &str)],
) -> Result<Value, EngineError> {
    request(
        lease,
        NativeRequest::scoped(Method::GET, path, query, None, METADATA_TIMEOUT),
    )
    .await
}

pub(crate) async fn request(
    lease: &mut ProjectLease<'_>,
    call: NativeRequest,
) -> Result<Value, EngineError> {
    let result = lease.job_request(&call).await?;
    if let Some(error) = result.get("error") {
        return Err(EngineError::Rejected(
            error.as_str().unwrap_or("Native error payload").to_owned(),
        ));
    }
    if result["success"] == false {
        return Err(EngineError::Rejected("Native operation failed".into()));
    }
    Ok(result)
}

struct InventoryWalk {
    pending: BTreeSet<String>,
    visited: BTreeSet<String>,
    files: BTreeMap<String, Option<ProgramFile>>,
    non_program: usize,
}

impl InventoryWalk {
    fn new(folder: &str) -> Self {
        Self {
            pending: BTreeSet::from([folder.into()]),
            visited: BTreeSet::new(),
            files: BTreeMap::new(),
            non_program: 0,
        }
    }

    fn next_folder(&mut self) -> Result<Option<String>, EngineError> {
        let Some(folder) = self.pending.pop_first() else {
            return Ok(None);
        };
        if !self.visited.insert(folder.clone()) || self.visited.len() > MAX_FOLDERS {
            return Err(EngineError::Invalid(
                "project folder inventory exceeds bounds",
            ));
        }
        Ok(Some(folder))
    }

    fn accept_subfolder(&mut self, folder: &str, row: &Value) -> Result<(), EngineError> {
        let path = child(folder, row.as_str().ok_or(EngineError::InvalidResponse)?)?;
        if !self.pending.insert(path) || self.visited.len() + self.pending.len() > MAX_FOLDERS {
            return Err(EngineError::Invalid(
                "duplicate or excessive project folders",
            ));
        }
        Ok(())
    }

    fn program_file(
        &mut self,
        path: &str,
        row: &Value,
    ) -> Result<Option<ProgramFile>, EngineError> {
        let kind = row["content_type"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?;
        if kind != "Program" {
            self.non_program += 1;
            return Ok(None);
        }
        Ok(Some(ProgramFile {
            path: path.into(),
            version: row["version"]
                .as_i64()
                .ok_or(EngineError::InvalidResponse)?,
            read_only: row["is_read_only"]
                .as_bool()
                .ok_or(EngineError::InvalidResponse)?,
        }))
    }

    fn accept_file(&mut self, folder: &str, row: &Value) -> Result<(), EngineError> {
        let name = row["name"].as_str().ok_or(EngineError::InvalidResponse)?;
        let path = child(folder, name)?;
        if row["path"] != path {
            return Err(EngineError::InvalidResponse);
        }
        let entry = self.program_file(&path, row)?;
        if self.files.insert(path, entry).is_some() || self.files.len() > MAX_FILES {
            return Err(EngineError::Invalid("duplicate or excessive project files"));
        }
        Ok(())
    }

    fn accept_listing(&mut self, folder: &str, result: &Value) -> Result<(), EngineError> {
        if result["current_folder"] != folder {
            return Err(EngineError::InvalidResponse);
        }
        for row in result["folders"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?
        {
            self.accept_subfolder(folder, row)?;
        }
        for row in result["files"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?
        {
            self.accept_file(folder, row)?;
        }
        Ok(())
    }

    fn selected(self, spec: &ProjectAnalysisJob) -> Result<(Vec<ProgramFile>, usize), EngineError> {
        let mut programs: Vec<_> = self.files.into_values().flatten().collect();
        if !spec.program_paths.is_empty() {
            let selected: BTreeSet<_> = spec.program_paths.iter().collect();
            programs.retain(|program| selected.contains(&program.path));
            if programs.len() != selected.len() {
                return Err(EngineError::Invalid(
                    "Selected program path absent from inventory",
                ));
            }
        }
        if programs.len() > spec.max_programs {
            return Err(EngineError::Invalid(
                "program count exceeds requested limit; select a smaller folder or increase max_programs",
            ));
        }
        Ok((programs, self.non_program))
    }
}

async fn inventory(
    lease: &mut ProjectLease<'_>,
    spec: &ProjectAnalysisJob,
    cancel: &watch::Receiver<bool>,
) -> Result<Option<(Vec<ProgramFile>, usize)>, EngineError> {
    let mut walk = InventoryWalk::new(&spec.folder);
    while let Some(folder) = walk.next_folder()? {
        if *cancel.borrow() {
            return Ok(None);
        }
        let result = get(lease, "/list_project_files", &[("folder", &folder)]).await?;
        walk.accept_listing(&folder, &result)?;
    }
    walk.selected(spec).map(Some)
}

pub(crate) async fn no_open_programs(lease: &mut ProjectLease<'_>) -> Result<bool, EngineError> {
    let value = get(lease, "/list_open_programs", &[]).await?;
    Ok(value["programs"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?
        .is_empty())
}

fn confirmed_open_name<'a>(value: &'a Value, path: &str) -> Result<&'a str, EngineError> {
    if value["success"] != true || value["path"] != path {
        return Err(EngineError::InvalidResponse);
    }
    value["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or(EngineError::InvalidResponse)
}

async fn confirmed_open_handle(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
) -> Result<(), EngineError> {
    let opened = get(lease, "/list_open_programs", &[]).await?;
    let list = opened["programs"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if list.len() != 1 || list[0]["path"] != path || list[0]["name"] != name {
        return Err(EngineError::Rejected(
            "Native program selection could not be verified; existing handles preserved".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn open(lease: &mut ProjectLease<'_>, path: &str) -> Result<String, EngineError> {
    let result = get(
        lease,
        "/open_program",
        &[("path", path), ("auto_analyze", "false")],
    )
    .await?;
    let name = confirmed_open_name(&result, path)?.to_owned();
    confirmed_open_handle(lease, path, &name).await?;
    Ok(name)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct AnalysisState {
    analyzed: bool,
    functions: u64,
}

async fn status(lease: &mut ProjectLease<'_>, name: &str) -> Result<AnalysisState, EngineError> {
    let value = get(lease, "/analysis_status", &[("program", name)]).await?;
    if value["name"].as_str() != Some(name) || value["analyzing"].as_bool() != Some(false) {
        return Err(EngineError::Rejected(
            "Native analysis state is active or unverified".into(),
        ));
    }
    Ok(AnalysisState {
        analyzed: value["analyzed"]
            .as_bool()
            .ok_or(EngineError::InvalidResponse)?,
        functions: value["function_count"]
            .as_u64()
            .ok_or(EngineError::InvalidResponse)?,
    })
}

pub(crate) async fn save_close(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
) -> Result<(), EngineError> {
    let saved = get(lease, "/save_program", &[("program", name)]).await?;
    if saved["success"] != true || saved["program"].as_str() != Some(name) {
        return Err(EngineError::InvalidResponse);
    }
    close(lease, path).await
}

fn native_close_call(path: &str) -> NativeRequest {
    NativeRequest::scoped(
        Method::POST,
        "/close_program",
        &[],
        Some(Arguments::from_iter([
            ("name".into(), json!(path)),
            ("save".into(), json!(true)),
        ])),
        METADATA_TIMEOUT,
    )
}

pub(crate) async fn close(lease: &mut ProjectLease<'_>, path: &str) -> Result<(), EngineError> {
    let closed = request(lease, native_close_call(path)).await?;
    if closed["closed_count"].as_u64() != Some(1) || !no_open_programs(lease).await? {
        return Err(EngineError::Rejected(
            "Program release not verified; refusing to continue".into(),
        ));
    }
    Ok(())
}

struct ProgramFailure<'a> {
    path: &'a str,
    name: &'a str,
    stage: &'a str,
    error: &'a EngineError,
}

fn owned_failed_program(value: &Value, input: &ProgramFailure<'_>) -> bool {
    matches!(value["programs"].as_array().map(Vec::as_slice),
        Some([row]) if row["path"]==input.path && row["name"]==input.name)
}

async fn preserved_failed_state(
    lease: &mut ProjectLease<'_>,
    input: &ProgramFailure<'_>,
) -> Result<AnalysisState, EngineError> {
    let handles = get(lease, "/list_open_programs", &[]).await?;
    if !owned_failed_program(&handles, input) {
        return Err(EngineError::Rejected(
            "Failed program ownership could not be verified; handles preserved".into(),
        ));
    }
    let before = status(lease, input.name).await?;
    save_close(lease, input.path, input.name).await?;
    let reopened = open(lease, input.path).await?;
    let after = status(lease, &reopened).await?;
    if reopened != input.name || before != after {
        return Err(EngineError::Rejected(
            "Failed program state differs after save/reopen; handle preserved".into(),
        ));
    }
    close(lease, input.path).await?;
    Ok(after)
}

fn failed_program_event(input: &ProgramFailure<'_>, after: &AnalysisState) -> Value {
    json!({"event":"program_failed","path":input.path,
        "failed_stage":input.stage,"reason":bounded_error(input.error),
        "partial_state_saved_verified":true,
        "native_analyzed_flag":after.analyzed,"function_count":after.functions,
        "analysis_complete":false})
}

async fn preserve_failed_program(
    lease: &mut ProjectLease<'_>,
    input: ProgramFailure<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let after = preserved_failed_state(lease, &input).await?;
    progress.failed += 1;
    checkpoint(progress, failed_program_event(&input, &after))?;
    progress.stage = "analysis".into();
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct ResumePlan {
    pub(crate) scope_sha256: String,
    pub(crate) programs: BTreeMap<String, Value>,
}

pub(crate) struct ExportContext<'a> {
    pub(crate) transfers: &'a Transfers,
    pub(crate) job_id: Uuid,
    pub(crate) resume: Option<&'a ResumePlan>,
    pub(crate) cancel: &'a watch::Receiver<bool>,
}

pub(crate) struct RunResources<'a> {
    pub(crate) export: Option<ExportContext<'a>>,
    pub(crate) transfers: Option<&'a Transfers>,
}

struct ExportTarget<'a> {
    path: &'a str,
    name: &'a str,
    timeout: u64,
}

fn add_export_bytes(progress: &mut Progress, artifact: &Value) -> Result<(), EngineError> {
    progress.export_bytes = progress
        .export_bytes
        .checked_add(
            artifact["size_bytes"]
                .as_u64()
                .ok_or(EngineError::InvalidResponse)?,
        )
        .filter(|value| *value <= project_export::MAX_JOB_EXPORT_BYTES)
        .ok_or_else(|| {
            EngineError::Rejected("Project export exceeds total artifact budget".into())
        })?;
    Ok(())
}

fn add_export_functions(
    progress: &mut Progress,
    coverage: &Value,
    reused: bool,
) -> Result<(), EngineError> {
    progress.functions_succeeded += coverage["succeeded"]
        .as_u64()
        .ok_or(EngineError::InvalidResponse)?;
    progress.functions_reused += if reused {
        coverage["succeeded"].as_u64().unwrap_or(0)
    } else {
        coverage["reused_functions"].as_u64().unwrap_or(0)
    };
    progress.functions_unknown += coverage["unknown"].as_u64().unwrap_or(0);
    progress.functions_failed += coverage["failed"]
        .as_u64()
        .ok_or(EngineError::InvalidResponse)?;
    progress.functions_not_attempted += coverage["not_attempted"].as_u64().unwrap_or(0);
    progress.external_without_local_body += coverage["external_without_local_body"]
        .as_u64()
        .unwrap_or(0);
    Ok(())
}

fn account_export(
    progress: &mut Progress,
    artifact: &Value,
    reused: bool,
) -> Result<(), EngineError> {
    add_export_bytes(progress, artifact)?;
    let coverage = &artifact["coverage"];
    add_export_functions(progress, coverage, reused)?;
    if coverage["complete"] == true {
        progress.export_complete += 1;
    } else {
        progress.export_incomplete += 1;
    }
    Ok(())
}

fn compatible_export_identity(previous: &Value, identity: &Value) -> bool {
    identity["resume_identity_verified"] == true
        && previous["identity"] == *identity
        && previous["artifact"]["coverage"]["complete"] == true
}

async fn reusable_export(
    lease: &mut ProjectLease<'_>,
    context: &ExportContext<'_>,
    target: &ExportTarget<'_>,
    identity: &Value,
    previous: Option<&Value>,
) -> Result<bool, EngineError> {
    let Some(previous) = previous else {
        return Ok(false);
    };
    if !compatible_export_identity(previous, identity) {
        return Ok(false);
    }
    let digest = project_export::current_inventory_digest(lease, target.name).await?;
    if previous["artifact"]["coverage"]["inventory_sha256"] != digest {
        return Ok(false);
    }
    Ok(project_export::verify_complete_export(
        context.transfers,
        target.path,
        identity,
        &previous["artifact"],
    )
    .await
    .is_ok())
}

struct ExportSlice<'a> {
    target: &'a ExportTarget<'a>,
    identity: &'a Value,
    previous: Option<&'a Value>,
}

async fn fresh_export(
    lease: &mut ProjectLease<'_>,
    context: &ExportContext<'_>,
    slice: ExportSlice<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(Value, bool), EngineError> {
    let outcome = project_export::export(
        lease,
        project_export::ExportRequest {
            transfers: context.transfers,
            job: context.job_id,
            path: slice.target.path,
            identity: slice.identity,
            timeout: slice.target.timeout,
            remaining_bytes: project_export::MAX_JOB_EXPORT_BYTES
                .saturating_sub(progress.export_bytes),
            cancel: context.cancel,
            previous: slice.previous,
        },
        |event| checkpoint(progress, event),
    )
    .await?;
    Ok((outcome.manifest, outcome.interrupted))
}

fn reused_export(progress: &mut Progress, previous: &Value) -> (Value, bool) {
    progress.reused += 1;
    let mut artifact = previous["artifact"].clone();
    artifact["readback_verified"] = json!(true);
    (artifact, false)
}

async fn export_selected(
    lease: &mut ProjectLease<'_>,
    context: &ExportContext<'_>,
    slice: ExportSlice<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(Value, bool, bool), EngineError> {
    let reused =
        reusable_export(lease, context, slice.target, slice.identity, slice.previous).await?;
    let (artifact, interrupted) = if reused {
        reused_export(
            progress,
            slice.previous.expect("verified previous checkpoint"),
        )
    } else {
        fresh_export(lease, context, slice, progress, checkpoint).await?
    };
    Ok((artifact, interrupted, reused))
}

async fn export_program(
    lease: &mut ProjectLease<'_>,
    context: &ExportContext<'_>,
    target: ExportTarget<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(Value, bool), EngineError> {
    let identity = project_export::identity(lease, target.path, target.name).await?;
    let previous = context
        .resume
        .and_then(|plan| plan.programs.get(target.path));
    let (artifact, interrupted, reused) = export_selected(
        lease,
        context,
        ExportSlice {
            target: &target,
            identity: &identity,
            previous,
        },
        progress,
        checkpoint,
    )
    .await?;
    account_export(progress, &artifact, reused)?;
    Ok((export_evidence(identity, artifact, reused), interrupted))
}

struct PreparedScope {
    spec: ProjectAnalysisJob,
    imported: BTreeMap<String, crate::firmware_job::ModuleIdentity>,
    programs: Vec<ProgramFile>,
    scope_sha256: String,
}

enum Prepared {
    Ready(Box<PreparedScope>),
    Finished(Value),
}

struct ScopeInput<'a> {
    spec: &'a ProjectAnalysisJob,
    cancel: &'a watch::Receiver<bool>,
    transfers: Option<&'a Transfers>,
    resume: Option<&'a ResumePlan>,
}

enum EarlyStop {
    FirmwareCancelled,
    FirmwareEmpty,
    InventoryCancelled,
}

fn stop_before_analysis(
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
    boundary: EarlyStop,
) -> Result<Prepared, EngineError> {
    let cancelled = !matches!(boundary, EarlyStop::FirmwareEmpty);
    progress.stage = if cancelled { "cancelled" } else { "finished" }.into();
    let mut summary = json!({"event":"summary","success":false,"cancelled":cancelled,
        "progress":progress});
    match boundary {
        EarlyStop::InventoryCancelled => summary["inventory_complete"] = json!(false),
        EarlyStop::FirmwareCancelled | EarlyStop::FirmwareEmpty => {
            summary["corpus_complete"] = json!(false)
        }
    }
    checkpoint(progress, summary.clone())?;
    Ok(Prepared::Finished(summary))
}

async fn imported_firmware(
    lease: &mut ProjectLease<'_>,
    input: &ScopeInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<BTreeMap<String, crate::firmware_job::ModuleIdentity>, EngineError> {
    crate::firmware_job::import(
        lease,
        crate::firmware_job::ImportInput {
            transfers: input.transfers.ok_or(EngineError::Configuration)?,
            spec: input.spec,
            cancel: input.cancel,
        },
        progress,
        checkpoint,
    )
    .await
}

fn firmware_project_spec(
    spec: &ProjectAnalysisJob,
    digest: &str,
    paths: &BTreeMap<String, crate::firmware_job::ModuleIdentity>,
) -> ProjectAnalysisJob {
    let mut scoped = spec.clone();
    scoped.folder = spec
        .firmware_existing_folder
        .clone()
        .unwrap_or_else(|| crate::firmware_job::folder(digest));
    scoped.program_paths = paths.keys().cloned().collect();
    scoped
}

async fn import_scope(
    lease: &mut ProjectLease<'_>,
    input: &ScopeInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<
    Option<(
        ProjectAnalysisJob,
        BTreeMap<String, crate::firmware_job::ModuleIdentity>,
    )>,
    EngineError,
> {
    let Some(digest) = &input.spec.firmware_sha256 else {
        return Ok(Some((input.spec.clone(), BTreeMap::new())));
    };
    let paths = imported_firmware(lease, input, progress, checkpoint).await?;
    if paths.is_empty() || *input.cancel.borrow() {
        return Ok(None);
    }
    Ok(Some((
        firmware_project_spec(input.spec, digest, &paths),
        paths,
    )))
}

fn scope_digest(programs: &[ProgramFile]) -> Result<String, EngineError> {
    let scope: Vec<_> = programs.iter().map(|program| &program.path).collect();
    let bytes = serde_json::to_vec(&scope).map_err(|_| EngineError::InvalidResponse)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

struct ScopeInventory {
    spec: ProjectAnalysisJob,
    imported: BTreeMap<String, crate::firmware_job::ModuleIdentity>,
    programs: Vec<ProgramFile>,
    non_program: usize,
}

fn validated_inventory_scope(
    inventory: &ScopeInventory,
    input: &ScopeInput<'_>,
) -> Result<String, EngineError> {
    if inventory.programs.is_empty() {
        return Err(EngineError::Invalid(
            "No programs in selected project scope",
        ));
    }
    let digest = scope_digest(&inventory.programs)?;
    if let Some(expected) = &inventory.spec.refresh_scope_sha256
        && (expected != &digest
            || inventory
                .spec
                .refresh_link_paths
                .iter()
                .any(|path| !inventory.programs.iter().any(|p| &p.path == path)))
    {
        return Err(EngineError::Invalid(
            "Link refresh requires the same saved scope and exact member paths",
        ));
    }
    if input
        .resume
        .is_some_and(|prior| prior.scope_sha256 != digest)
    {
        return Err(EngineError::CallerRejected(
            "Project scope changed since the selected resume checkpoint".into(),
        ));
    }
    Ok(digest)
}

fn record_inventory_header(
    inventory: &ScopeInventory,
    scope_sha256: &str,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let bytes =
        serde_json::to_vec(&inventory.programs).map_err(|_| EngineError::InvalidResponse)?;
    progress.total = inventory.programs.len();
    progress.non_program_files = inventory.non_program;
    progress.inventory_sha256 = Some(format!("{:x}", Sha256::digest(&bytes)));
    progress.stage = "analysis".into();
    checkpoint(
        progress,
        json!({"event":"inventory","programs":inventory.programs,
        "non_program_files":inventory.non_program,
        "inventory_sha256":progress.inventory_sha256,"scope_sha256":scope_sha256}),
    )
}

fn deferred_program(mut program: CompletedProgram) -> DeferredProgram {
    program.event["event"] = json!("program_analysis_verified");
    DeferredProgram {
        path: program.path,
        name: program.reopened,
        event: program.event,
    }
}

fn recorded_inventory(
    inventory: ScopeInventory,
    input: &ScopeInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Prepared, EngineError> {
    let scope_sha256 = validated_inventory_scope(&inventory, input)?;
    record_inventory_header(&inventory, &scope_sha256, progress, checkpoint)?;
    Ok(Prepared::Ready(Box::new(PreparedScope {
        spec: inventory.spec,
        imported: inventory.imported,
        programs: inventory.programs,
        scope_sha256,
    })))
}

struct ImportedScope {
    spec: ProjectAnalysisJob,
    imported: BTreeMap<String, crate::firmware_job::ModuleIdentity>,
}

fn stop_firmware_scope(
    input: &ScopeInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Prepared, EngineError> {
    let boundary = if *input.cancel.borrow() {
        EarlyStop::FirmwareCancelled
    } else {
        EarlyStop::FirmwareEmpty
    };
    stop_before_analysis(progress, checkpoint, boundary)
}

async fn scoped_inventory(
    lease: &mut ProjectLease<'_>,
    input: &ScopeInput<'_>,
    source: ImportedScope,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Prepared, EngineError> {
    let Some((programs, non_program)) = inventory(lease, &source.spec, input.cancel).await? else {
        return stop_before_analysis(progress, checkpoint, EarlyStop::InventoryCancelled);
    };
    recorded_inventory(
        ScopeInventory {
            spec: source.spec,
            imported: source.imported,
            programs,
            non_program,
        },
        input,
        progress,
        checkpoint,
    )
}

async fn prepare_scope(
    lease: &mut ProjectLease<'_>,
    input: ScopeInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Prepared, EngineError> {
    started_project_scope(lease, &input, progress, checkpoint).await?;
    let Some((scoped, imported)) = import_scope(lease, &input, progress, checkpoint).await? else {
        return stop_firmware_scope(&input, progress, checkpoint);
    };
    scoped_inventory(
        lease,
        &input,
        ImportedScope {
            spec: scoped,
            imported,
        },
        progress,
        checkpoint,
    )
    .await
}

#[derive(Default)]
struct RecoveryOutput {
    created: u64,
    decoded: u64,
    entries: BTreeSet<String>,
    details: Value,
}

struct RecoveryInput<'a> {
    spec: &'a ProjectAnalysisJob,
    cancel: &'a watch::Receiver<bool>,
    path: &'a str,
    name: &'a str,
}

fn recovery_kind(spec: &ProjectAnalysisJob) -> &'static str {
    if spec.recover_functions {
        "native_function_evidence"
    } else {
        "decoded_direct_call"
    }
}

fn recovery_endpoint(spec: &ProjectAnalysisJob) -> &'static str {
    if spec.recover_functions {
        "/recover_evidenced_functions"
    } else {
        "/recover_direct_call_functions"
    }
}

struct RecoveryRound<'a> {
    rows: &'a [Value],
    created: u64,
    decoded: u64,
    unresolved: u64,
    converged: bool,
    bounded: bool,
}

fn recovery_count(value: &Value, key: &str, max: u64) -> Result<u64, EngineError> {
    value
        .get(key)
        .map_or(Some(0), Value::as_u64)
        .filter(|count| *count <= max)
        .ok_or(EngineError::InvalidResponse)
}

fn confirmed_recovery_header(value: &Value, input: &RecoveryInput<'_>) -> Result<(), EngineError> {
    if value["success"] != true
        || value["program"] != input.name
        || value["dry_run"] != false
        || value["evidence_kind"] != recovery_kind(input.spec)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

fn required_created_count(value: &Value) -> Result<u64, EngineError> {
    value["created"]
        .as_u64()
        .filter(|count| *count <= 128)
        .ok_or(EngineError::InvalidResponse)
}

fn decoded_recovery_round(value: &Value) -> Result<RecoveryRound<'_>, EngineError> {
    let created = required_created_count(value)?;
    let rows = value["results"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    Ok(RecoveryRound {
        rows,
        created,
        decoded: recovery_count(value, "decoded_entries", created)?,
        unresolved: recovery_count(value, "unresolved_entries", 128)?,
        converged: value["converged"]
            .as_bool()
            .ok_or(EngineError::InvalidResponse)?,
        bounded: value["bounded"]
            .as_bool()
            .ok_or(EngineError::InvalidResponse)?,
    })
}

fn recovery_round<'a>(
    value: &'a Value,
    input: &RecoveryInput<'_>,
) -> Result<RecoveryRound<'a>, EngineError> {
    confirmed_recovery_header(value, input)?;
    let round = decoded_recovery_round(value)?;
    validate_recovery_round(&round, input.spec)?;
    Ok(round)
}

fn validate_recovery_round(
    round: &RecoveryRound<'_>,
    spec: &ProjectAnalysisJob,
) -> Result<(), EngineError> {
    let created = round
        .rows
        .iter()
        .filter(|row| row["state"] == "created")
        .count() as u64;
    let valid_states = round
        .rows
        .iter()
        .all(|row| matches!(row["state"].as_str(), Some("created" | "rejected")));
    if (round.converged && (round.bounded || round.unresolved > 0))
        || (!spec.recover_functions && round.decoded > 0)
        || round.rows.len() > 128
        || !valid_states
        || created != round.created
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

fn supported_recovery_kind(kind: &str, spec: &ProjectAnalysisJob) -> bool {
    matches!(
        kind,
        "decoded_direct_call"
            | "typed_function_pointer"
            | "native_computed_call_reference"
            | "native_external_entry_point"
            | "native_typed_pointer_store"
    ) && (spec.recover_functions || kind == "decoded_direct_call")
}

fn recovery_row_source(row: &Value) -> Result<&str, EngineError> {
    row["source"]
        .as_str()
        .or_else(|| row["caller"].as_str())
        .filter(|text| !text.is_empty() && text.len() <= 512)
        .ok_or(EngineError::InvalidResponse)
}

fn recovery_evidence(
    row: &Value,
    spec: &ProjectAnalysisJob,
) -> Result<(String, Value), EngineError> {
    let selector = project_export::selector(row)?;
    let kind = row["evidence_kind"]
        .as_str()
        .unwrap_or("decoded_direct_call");
    if !supported_recovery_kind(kind, spec) {
        return Err(EngineError::InvalidResponse);
    }
    let source = recovery_row_source(row)?;
    let evidence = json!({"entry":selector,"source":source,"evidence_kind":kind});
    Ok((selector, evidence))
}

#[derive(Default)]
struct RecoveryAggregate {
    output: RecoveryOutput,
    unresolved: u64,
    rejected: usize,
    rounds: usize,
    converged: bool,
    bounded: bool,
    evidence: Vec<Value>,
}

impl RecoveryAggregate {
    fn append_created_rows(
        &mut self,
        round: &RecoveryRound<'_>,
        spec: &ProjectAnalysisJob,
    ) -> Result<(), EngineError> {
        for row in round.rows.iter().filter(|row| row["state"] == "created") {
            let (selector, evidence) = recovery_evidence(row, spec)?;
            if !self.output.entries.insert(selector) {
                return Err(EngineError::InvalidResponse);
            }
            self.evidence.push(evidence);
        }
        Ok(())
    }

    fn accept(
        &mut self,
        round: RecoveryRound<'_>,
        spec: &ProjectAnalysisJob,
    ) -> Result<(), EngineError> {
        self.append_created_rows(&round, spec)?;
        self.output.created += round.created;
        self.output.decoded += round.decoded;
        self.unresolved += round.unresolved;
        self.rejected += round
            .rows
            .iter()
            .filter(|row| row["state"] == "rejected")
            .count();
        self.rounds += 1;
        self.converged = round.converged;
        self.bounded = round.bounded;
        Ok(())
    }

    fn finish(mut self, spec: &ProjectAnalysisJob) -> RecoveryOutput {
        self.output.details = json!({"created":self.output.created,
            "converged":self.converged,"bounded":self.bounded,
            "rejected":self.rejected,"rounds":self.rounds,
            "decoded_entries":self.output.decoded,"unresolved_entries":self.unresolved,
            "evidence_kind":recovery_kind(spec),"created_entries":self.evidence});
        self.output
    }
}

async fn recovery_request(
    lease: &mut ProjectLease<'_>,
    input: &RecoveryInput<'_>,
) -> Result<Value, EngineError> {
    request(
        lease,
        NativeRequest::scoped(
            Method::POST,
            recovery_endpoint(input.spec),
            &[("program", input.name)],
            Some(Arguments::from_iter([
                ("dry_run".into(), json!(false)),
                ("max_candidates".into(), json!(128)),
                ("max_passes".into(), json!(4)),
            ])),
            Duration::from_secs(input.spec.timeout_seconds),
        ),
    )
    .await
}

fn recovery_allowed(input: &RecoveryInput<'_>, progress: &mut Progress) -> bool {
    let enabled = input.spec.recover_direct_calls || input.spec.recover_functions;
    if enabled && *input.cancel.borrow() {
        progress.recovery_incomplete += 1;
    }
    enabled && !*input.cancel.borrow()
}

fn recovery_started(
    input: &RecoveryInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    progress.stage = "recover_direct_calls".into();
    checkpoint(
        progress,
        json!({"event":"recovery_started","path":input.path}),
    )
}

async fn preserve_rejected_recovery(
    lease: &mut ProjectLease<'_>,
    input: &RecoveryInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
    error: &EngineError,
) -> Result<(), EngineError> {
    preserve_failed_program(
        lease,
        ProgramFailure {
            path: input.path,
            name: input.name,
            stage: "recovery",
            error,
        },
        progress,
        checkpoint,
    )
    .await
}

async fn checked_recovery_value(
    lease: &mut ProjectLease<'_>,
    input: &RecoveryInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    match recovery_request(lease, input).await {
        Ok(value) => Ok(Some(value)),
        Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
            if lease.confirmed() =>
        {
            preserve_rejected_recovery(lease, input, progress, checkpoint, &error).await?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn completed_recovery(
    aggregate: RecoveryAggregate,
    input: &RecoveryInput<'_>,
    progress: &mut Progress,
) -> RecoveryOutput {
    if !aggregate.converged || aggregate.bounded {
        progress.recovery_incomplete += 1;
    }
    progress.stage = "analysis".into();
    aggregate.finish(input.spec)
}

async fn recover_program(
    lease: &mut ProjectLease<'_>,
    input: RecoveryInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<RecoveryOutput>, EngineError> {
    if !recovery_allowed(&input, progress) {
        return Ok(Some(RecoveryOutput::default()));
    }
    recovery_started(&input, progress, checkpoint)?;
    let mut aggregate = RecoveryAggregate::default();
    for _ in 0..MAX_RECOVERY_ROUNDS {
        let Some(value) = checked_recovery_value(lease, &input, progress, checkpoint).await? else {
            return Ok(None);
        };
        let round = recovery_round(&value, &input)?;
        let done =
            round.converged || !round.bounded || round.created == 0 || *input.cancel.borrow();
        aggregate.accept(round, input.spec)?;
        if done {
            break;
        }
    }
    Ok(Some(completed_recovery(aggregate, &input, progress)))
}

struct StageInput<'a> {
    spec: &'a ProjectAnalysisJob,
    cancel: &'a watch::Receiver<bool>,
    path: &'a str,
    name: &'a str,
    // Optional receipts from this module's native first analysis only.
    firmware: Value,
}

#[derive(Clone, Copy)]
enum NativeStage {
    Typing,
    Table,
    Guid,
}

impl NativeStage {
    fn label(self) -> &'static str {
        match self {
            Self::Typing => "uefi_typing",
            Self::Table => "uefi_table_propagation",
            Self::Guid => "guid_discovery",
        }
    }

    fn started(self) -> &'static str {
        match self {
            Self::Typing => "uefi_typing_started",
            Self::Table => "uefi_table_propagation_started",
            Self::Guid => "guid_discovery_started",
        }
    }

    fn mark_incomplete(self, progress: &mut Progress) {
        match self {
            Self::Typing => progress.uefi_typing_incomplete += 1,
            Self::Table => progress.uefi_table_incomplete += 1,
            Self::Guid => progress.guid_discovery_incomplete += 1,
        }
    }

    fn enabled(self, spec: &ProjectAnalysisJob) -> bool {
        match self {
            Self::Typing => spec.apply_uefi_types,
            Self::Table => spec.propagate_uefi_tables,
            Self::Guid => spec.discover_uefi_guids,
        }
    }

    fn candidate_kind(self) -> CandidateKind {
        match self {
            Self::Table => CandidateKind::Table,
            Self::Guid => CandidateKind::Guid,
            Self::Typing => CandidateKind::Guid,
        }
    }
}

struct NativeStageAttempt {
    kind: NativeStage,
    result: Result<Value, EngineError>,
}

fn begin_native_stage(
    input: &StageInput<'_>,
    kind: NativeStage,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    progress.stage = kind.label().into();
    checkpoint(progress, json!({"event":kind.started(),"path":input.path}))
}

async fn checked_stage_outcome(
    lease: &mut ProjectLease<'_>,
    input: &StageInput<'_>,
    attempt: NativeStageAttempt,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    match attempt.result {
        Ok(value) => Ok(Some(value)),
        Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
            if lease.confirmed() =>
        {
            let rejected = StageRejection {
                input,
                kind: attempt.kind,
                error: &error,
            };
            save_stage_rejection(lease, rejected, progress, checkpoint).await?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

struct CandidatePhase<'a, 'b> {
    input: &'a StageInput<'b>,
    typing: &'a Value,
    kind: NativeStage,
}

fn candidate_stage_ready(phase: &CandidatePhase<'_, '_>, progress: &mut Progress) -> bool {
    let enabled = phase.kind.enabled(phase.input.spec);
    let ready = enabled && phase.typing["complete"] == true && !*phase.input.cancel.borrow();
    if enabled && !ready {
        phase.kind.mark_incomplete(progress);
    }
    ready
}

async fn candidate_result(
    lease: &mut ProjectLease<'_>,
    phase: &CandidatePhase<'_, '_>,
) -> Result<Value, EngineError> {
    let input = phase.input;
    let request = CandidateRequest {
        path: input.path,
        name: input.name,
        verify_only: false,
        timeout: input.spec.timeout_seconds,
        kind: phase.kind.candidate_kind(),
    };
    // Recovery runs between table propagation and discovery and can add references.
    let receipt = match request.kind {
        CandidateKind::Table => input.firmware.get("tables"),
        CandidateKind::Guid if input.spec.recover_direct_calls || input.spec.recover_functions => {
            None
        }
        CandidateKind::Guid => input.firmware.get("guids"),
    };
    if let Some(value) = receipt {
        return validate_candidates(value.clone(), request);
    }
    semantic_candidates(lease, request).await
}

fn native_stage_finished(progress: &mut Progress, kind: NativeStage, value: &Value) {
    if value["complete"] != true {
        kind.mark_incomplete(progress);
    }
    progress.stage = "analysis".into();
}

struct StageRejection<'a, 'b> {
    input: &'a StageInput<'b>,
    kind: NativeStage,
    error: &'a EngineError,
}

async fn save_stage_rejection(
    lease: &mut ProjectLease<'_>,
    failed: StageRejection<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    failed.kind.mark_incomplete(progress);
    preserve_failed_program(
        lease,
        ProgramFailure {
            path: failed.input.path,
            name: failed.input.name,
            stage: failed.kind.label(),
            error: failed.error,
        },
        progress,
        checkpoint,
    )
    .await
}

async fn candidate_stage(
    lease: &mut ProjectLease<'_>,
    phase: CandidatePhase<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    if !candidate_stage_ready(&phase, progress) {
        return Ok(Some(Value::Null));
    }
    begin_native_stage(phase.input, phase.kind, progress, checkpoint)?;
    let result = candidate_result(lease, &phase).await;
    let attempt = NativeStageAttempt {
        kind: phase.kind,
        result,
    };
    let Some(value) =
        checked_stage_outcome(lease, phase.input, attempt, progress, checkpoint).await?
    else {
        return Ok(None);
    };
    native_stage_finished(progress, phase.kind, &value);
    Ok(Some(value))
}

fn typing_stage_ready(input: &StageInput<'_>, progress: &mut Progress) -> bool {
    if !input.spec.apply_uefi_types {
        return false;
    }
    if *input.cancel.borrow() {
        NativeStage::Typing.mark_incomplete(progress);
        return false;
    }
    true
}

async fn typing_stage_value(
    lease: &mut ProjectLease<'_>,
    input: &StageInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    let result = match input.firmware.get("typing") {
        Some(value) => validate_typing(value.clone(), input.path, input.name, false),
        None => {
            uefi_typing(
                lease,
                input.path,
                input.name,
                false,
                input.spec.timeout_seconds,
            )
            .await
        }
    };
    let attempt = NativeStageAttempt {
        kind: NativeStage::Typing,
        result,
    };
    checked_stage_outcome(lease, input, attempt, progress, checkpoint).await
}

async fn typing_stage(
    lease: &mut ProjectLease<'_>,
    input: &StageInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    if !typing_stage_ready(input, progress) {
        return Ok(Some(Value::Null));
    }
    begin_native_stage(input, NativeStage::Typing, progress, checkpoint)?;
    let Some(value) = typing_stage_value(lease, input, progress, checkpoint).await? else {
        return Ok(None);
    };
    native_stage_finished(progress, NativeStage::Typing, &value);
    Ok(Some(value))
}

async fn table_stage(
    lease: &mut ProjectLease<'_>,
    input: &StageInput<'_>,
    typing: &Value,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    candidate_stage(
        lease,
        CandidatePhase {
            input,
            typing,
            kind: NativeStage::Table,
        },
        progress,
        checkpoint,
    )
    .await
}

async fn guid_stage(
    lease: &mut ProjectLease<'_>,
    input: &StageInput<'_>,
    typing: &Value,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    candidate_stage(
        lease,
        CandidatePhase {
            input,
            typing,
            kind: NativeStage::Guid,
        },
        progress,
        checkpoint,
    )
    .await
}

async fn native_analysis_request(
    lease: &mut ProjectLease<'_>,
    input: &StageInput<'_>,
) -> Result<Value, EngineError> {
    request(
        lease,
        NativeRequest::scoped(
            Method::POST,
            "/run_analysis",
            &[("program", input.name)],
            None,
            Duration::from_secs(input.spec.timeout_seconds),
        ),
    )
    .await
}

async fn failed_analysis_stage(
    lease: &mut ProjectLease<'_>,
    input: &StageInput<'_>,
    error: &EngineError,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    preserve_failed_program(
        lease,
        ProgramFailure {
            path: input.path,
            name: input.name,
            stage: "analysis",
            error,
        },
        progress,
        checkpoint,
    )
    .await
}

fn confirmed_analysis_result(value: &Value, input: &StageInput<'_>) -> Result<(), EngineError> {
    if value["success"] != true || value["program"] != input.name {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

async fn run_analysis_stage(
    lease: &mut ProjectLease<'_>,
    input: &mut StageInput<'_>,
    before: &AnalysisState,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<bool>, EngineError> {
    if !input.spec.reanalyze && before.analyzed {
        return Ok(Some(false));
    }
    if !input.spec.refresh_link_paths.is_empty() {
        close(lease, input.path).await?;
        return Err(EngineError::Invalid(
            "Refresh requires previously analyzed programs",
        ));
    }
    let value = match native_analysis_request(lease, input).await {
        Ok(value) => value,
        Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
            if lease.confirmed() =>
        {
            failed_analysis_stage(lease, input, &error, progress, checkpoint).await?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    confirmed_analysis_result(&value, input)?;
    if input.spec.firmware_sha256.is_some()
        && input.spec.apply_uefi_types
        && let Some(receipts) = value.get("firmware")
    {
        if !receipts["typing"].is_object() {
            return Err(EngineError::InvalidResponse);
        }
        input.firmware = receipts.clone();
    }
    Ok(Some(true))
}

struct ProgramEvidence {
    before: AnalysisState,
    ran: bool,
    typing: Value,
    tables: Value,
    discovered: Value,
    recovery: RecoveryOutput,
}

impl ProgramEvidence {
    fn unchanged(&self) -> bool {
        !self.ran
            && self.recovery.created == 0
            && self.typing["changed"] != true
            && self.tables["changed"] != true
            && self.discovered["changed"] != true
    }

    fn tally_guid(&self, progress: &mut Progress) {
        if self.discovered.get("evidence_sha256").is_none() {
            return;
        }
        progress.guid_discovery_typed += self.discovered["typed_count"]
            .as_u64()
            .expect("verified count");
        progress.guid_discovery_created += self.discovered["created_count"]
            .as_u64()
            .expect("verified count");
        progress.guid_discovery_blocked += self.discovered["blocked_count"]
            .as_u64()
            .expect("verified count");
        if self.discovered["complete"] == true {
            progress.guid_discovery_verified += 1;
        }
    }

    fn tally_tables(&self, progress: &mut Progress) {
        if self.tables.get("evidence_sha256").is_none() {
            return;
        }
        progress.uefi_table_created += self.tables["created_count"]
            .as_u64()
            .expect("verified count");
        if self.tables["complete"] == true {
            progress.uefi_table_verified += 1;
        }
    }

    fn tally_typing(&self, progress: &mut Progress) {
        if self.typing["complete"] != true {
            return;
        }
        progress.uefi_typing_verified += 1;
        if self.typing["changed"] == true {
            progress.uefi_typing_changed += 1;
        }
    }

    fn tally_recovery(&self, progress: &mut Progress) {
        if self.recovery.entries.is_empty() {
            return;
        }
        progress.recovered_functions += self.recovery.created;
        progress.recovery_decoded_entries += self.recovery.decoded;
    }

    fn tally(&self, progress: &mut Progress) {
        self.tally_guid(progress);
        self.tally_tables(progress);
        self.tally_typing(progress);
        self.tally_recovery(progress);
    }

    fn event(self, input: &StageInput<'_>, readback: &AnalysisState) -> Value {
        let mut event = json!({"event":"program_verified","path":input.path,"name":input.name,
            "analysis_executed":self.ran,"native_analyzed_flag":readback.analyzed,
            "function_count":readback.functions,"before_function_count":self.before.functions,
            "direct_call_recovery":self.recovery.details});
        if input.spec.apply_uefi_types {
            event["uefi_typing"] = self.typing;
        }
        if input.spec.discover_uefi_guids {
            event["guid_discovery"] = self.discovered;
        }
        if input.spec.propagate_uefi_tables {
            event["uefi_tables"] = self.tables;
        }
        event
    }
}

struct ReadbackContext<'a, 'b> {
    stage: &'a StageInput<'b>,
    identity: Option<&'a crate::firmware_job::ModuleIdentity>,
    export_requested: bool,
}

async fn checked_analysis(
    lease: &mut ProjectLease<'_>,
    context: &ReadbackContext<'_, '_>,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
    progress: &mut Progress,
) -> Result<Option<AnalysisState>, EngineError> {
    let after = status(lease, context.stage.name).await?;
    if after.analyzed {
        return Ok(Some(after));
    }
    let error = EngineError::Rejected("Native analysis did not report analyzed=true".into());
    let failure = ProgramFailure {
        path: context.stage.path,
        name: context.stage.name,
        stage: "analysis_readback",
        error: &error,
    };
    preserve_failed_program(lease, failure, progress, checkpoint).await?;
    Ok(None)
}

fn validate_saved_readback(
    expected_name: &str,
    reopened: &str,
    before: &AnalysisState,
    after: &AnalysisState,
) -> Result<(), EngineError> {
    if before != after || reopened != expected_name {
        return Err(EngineError::Rejected(
            "Saved analysis flag or function count differs after reopen; open program preserved"
                .into(),
        ));
    }
    Ok(())
}

async fn save_readback(
    lease: &mut ProjectLease<'_>,
    context: &ReadbackContext<'_, '_>,
    evidence: &ProgramEvidence,
    after: &AnalysisState,
) -> Result<(String, AnalysisState), EngineError> {
    let stage = context.stage;
    let skip_save =
        (context.export_requested || stage.spec.link_guid_candidates) && evidence.unchanged();
    if skip_save {
        close(lease, stage.path).await?;
    } else {
        save_close(lease, stage.path, stage.name).await?;
    }
    let reopened = open(lease, stage.path).await?;
    let readback = status(lease, &reopened).await?;
    validate_saved_readback(stage.name, &reopened, after, &readback)?;
    if let Some(identity) = context.identity {
        identity.verify(lease, stage.path, &reopened).await?;
    }
    Ok((reopened, readback))
}

struct NativeEvidence<'a> {
    path: &'a str,
    name: &'a str,
    typing: &'a Value,
    discovered: &'a Value,
    tables: &'a Value,
    timeout: u64,
}

async fn verify_guid_and_typing(
    lease: &mut ProjectLease<'_>,
    evidence: &NativeEvidence<'_>,
) -> Result<(), EngineError> {
    verify_uefi_typing(
        lease,
        evidence.path,
        evidence.name,
        evidence.typing,
        evidence.timeout,
    )
    .await?;
    verify_guid_discovery(
        lease,
        evidence.path,
        evidence.name,
        evidence.discovered,
        evidence.timeout,
    )
    .await
}

fn export_evidence(identity: Value, artifact: Value, reused: bool) -> Value {
    json!({"identity":identity,"artifact":artifact,"reused":reused})
}

fn export_link_started(
    item: &DeferredProgram,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    progress.stage = "decompile".into();
    checkpoint(
        progress,
        json!({"event":"decompile_started","path":item.path}),
    )
}

fn export_link_unknown(
    item: &mut DeferredProgram,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    item.event["event"] = json!("program_export_checkpoint");
    checkpoint(progress, item.event.clone())?;
    Err(EngineError::OutcomeUnknown)
}

async fn checked_scope_open(lease: &mut ProjectLease<'_>) -> Result<(), EngineError> {
    if !no_open_programs(lease).await? {
        return Err(EngineError::CallerRejected(
            "Project sweep requires no open program handles; save and close them explicitly first"
                .into(),
        ));
    }
    Ok(())
}

fn check_parallel_candidate(
    evidence: &NativeEvidence<'_>,
    kind: CandidateKind,
    prior: &Value,
    value: Value,
) -> Result<(), EngineError> {
    let input = CandidateRequest {
        path: evidence.path,
        name: evidence.name,
        verify_only: true,
        timeout: evidence.timeout,
        kind,
    };
    if !same_semantic_evidence(&validate_candidates(value, input)?, prior) {
        return Err(changed_semantic_evidence(kind));
    }
    Ok(())
}

fn check_parallel_readback(e: &NativeEvidence<'_>, mut response: Value) -> Result<(), EngineError> {
    let typing = &response["typing"];
    if !uefi_response_identity(typing, e.path, e.name, true)
        || !valid_uefi_receipt(typing, true)
        || typing["complete"] != true
        || typing["signature_sha256"] != e.typing["signature_sha256"]
    {
        return Err(EngineError::InvalidResponse);
    }
    check_parallel_candidate(
        e,
        CandidateKind::Guid,
        e.discovered,
        response["guids"].take(),
    )?;
    check_parallel_candidate(e, CandidateKind::Table, e.tables, response["tables"].take())
}

async fn parallel_readback(
    lease: &mut ProjectLease<'_>,
    e: &NativeEvidence<'_>,
) -> Result<(), EngineError> {
    let call = NativeRequest::scoped(
        Method::GET,
        "/verify_firmware_evidence",
        &[("program", e.path)],
        None,
        Duration::from_secs(e.timeout),
    );
    check_parallel_readback(e, request(lease, call).await?)
}

async fn verify_evidence(
    lease: &mut ProjectLease<'_>,
    evidence: NativeEvidence<'_>,
) -> Result<(), EngineError> {
    if evidence.typing["complete"] == true
        && evidence.discovered.get("evidence_sha256").is_some()
        && evidence.tables.get("evidence_sha256").is_some()
        && lease.features().await.parallel_readback
    {
        return parallel_readback(lease, &evidence).await;
    }
    verify_guid_and_typing(lease, &evidence).await?;
    verify_semantic_candidates(
        lease,
        CandidateVerification {
            path: evidence.path,
            name: evidence.name,
            prior: evidence.tables,
            timeout: evidence.timeout,
            kind: CandidateKind::Table,
        },
    )
    .await
}

async fn verify_native_evidence(
    lease: &mut ProjectLease<'_>,
    input: &StageInput<'_>,
    reopened: &str,
    evidence: &ProgramEvidence,
) -> Result<(), EngineError> {
    verify_evidence(
        lease,
        NativeEvidence {
            path: input.path,
            name: reopened,
            typing: &evidence.typing,
            discovered: &evidence.discovered,
            tables: &evidence.tables,
            timeout: input.spec.timeout_seconds,
        },
    )
    .await?;
    if !evidence.recovery.entries.is_empty() {
        project_export::verify_entries(lease, reopened, &evidence.recovery.entries).await?;
    }
    Ok(())
}

struct ProgramContext<'a, 'b> {
    spec: &'a ProjectAnalysisJob,
    cancel: &'a watch::Receiver<bool>,
    imported: &'a BTreeMap<String, crate::firmware_job::ModuleIdentity>,
    export: &'a Option<ExportContext<'b>>,
}

struct DeferredProgram {
    path: String,
    name: String,
    event: Value,
}

fn initial_program_event(
    file: &ProgramFile,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    progress.current_program = Some(file.path.clone());
    checkpoint(
        progress,
        json!({"event":"program_started","path":file.path}),
    )?;
    if !file.read_only {
        return Ok(true);
    }
    progress.skipped += 1;
    checkpoint(
        progress,
        json!({"event":"program_skipped","path":file.path,
        "reason":"read_only"}),
    )?;
    Ok(false)
}

async fn checked_program_open(
    lease: &mut ProjectLease<'_>,
    file: &ProgramFile,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<String>, EngineError> {
    match open(lease, &file.path).await {
        Ok(name) => Ok(Some(name)),
        Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
            if lease.confirmed() =>
        {
            if !no_open_programs(lease).await? {
                return Err(error);
            }
            progress.failed += 1;
            checkpoint(
                progress,
                json!({"event":"program_failed","path":file.path,
                    "reason":bounded_error(&error)}),
            )?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

struct MappedProgram<'a, 'b, 'c> {
    file: &'a ProgramFile,
    context: &'a ProgramContext<'b, 'c>,
    name: &'a str,
}

async fn checked_program_mapping(
    lease: &mut ProjectLease<'_>,
    item: MappedProgram<'_, '_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let identity = item.context.imported.get(&item.file.path);
    if let Some(identity) = identity {
        identity.verify(lease, &item.file.path, item.name).await?;
    }
    if identity.is_none_or(|identity| identity.native_mapping_verified) {
        return Ok(true);
    }
    close(lease, &item.file.path).await?;
    progress.firmware_mapping_unavailable += 1;
    progress.skipped += 1;
    checkpoint(
        progress,
        json!({"event":"program_skipped","path":item.file.path,
        "reason":"no_initialized_executable_mapping","provenance_verified":true}),
    )?;
    Ok(false)
}

fn valid_repaired_analysis(
    file: &ProgramFile,
    context: &ProgramContext<'_, '_>,
    before: &AnalysisState,
) -> Result<(), EngineError> {
    if before.analyzed
        && context
            .imported
            .get(&file.path)
            .is_some_and(|identity| identity.mapping_repaired)
    {
        return Err(EngineError::Rejected(
            "Repaired mapping retained stale analyzed state; open program preserved".into(),
        ));
    }
    Ok(())
}

fn mapped_input<'a, 'b, 'c>(
    file: &'a ProgramFile,
    context: &'a ProgramContext<'b, 'c>,
    name: &'a str,
) -> MappedProgram<'a, 'b, 'c> {
    MappedProgram {
        file,
        context,
        name,
    }
}

fn analyzed_stage<'a>(
    task: &'a AnalyzedProgram,
    context: &'a ProgramContext<'_, '_>,
) -> StageInput<'a> {
    StageInput {
        spec: context.spec,
        cancel: context.cancel,
        path: &task.file.path,
        name: &task.name,
        firmware: Value::Null,
    }
}

fn recovery_input<'a>(stages: &'a StageInput<'_>) -> RecoveryInput<'a> {
    RecoveryInput {
        spec: stages.spec,
        cancel: stages.cancel,
        path: stages.path,
        name: stages.name,
    }
}

async fn open_analyzable_program(
    lease: &mut ProjectLease<'_>,
    file: &ProgramFile,
    context: &ProgramContext<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<(String, AnalysisState)>, EngineError> {
    if !initial_program_event(file, progress, checkpoint)? {
        return Ok(None);
    }
    let Some(name) = checked_program_open(lease, file, progress, checkpoint).await? else {
        return Ok(None);
    };
    let mapping = mapped_input(file, context, &name);
    if !checked_program_mapping(lease, mapping, progress, checkpoint).await? {
        return Ok(None);
    }
    let before = status(lease, &name).await?;
    valid_repaired_analysis(file, context, &before)?;
    Ok(Some((name, before)))
}

struct EarlyEvidence {
    ran: bool,
    typing: Value,
    tables: Value,
}

struct LateEvidence {
    discovered: Value,
    recovery: RecoveryOutput,
}

async fn early_evidence(
    lease: &mut ProjectLease<'_>,
    stages: &mut StageInput<'_>,
    before: &AnalysisState,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<EarlyEvidence>, EngineError> {
    let Some(ran) = run_analysis_stage(lease, stages, before, progress, checkpoint).await? else {
        return Ok(None);
    };
    let Some(typing) = typing_stage(lease, stages, progress, checkpoint).await? else {
        return Ok(None);
    };
    let Some(tables) = table_stage(lease, stages, &typing, progress, checkpoint).await? else {
        return Ok(None);
    };
    Ok(Some(EarlyEvidence {
        ran,
        typing,
        tables,
    }))
}

async fn late_evidence(
    lease: &mut ProjectLease<'_>,
    stages: &StageInput<'_>,
    typing: &Value,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<LateEvidence>, EngineError> {
    let Some(recovery) =
        recover_program(lease, recovery_input(stages), progress, checkpoint).await?
    else {
        return Ok(None);
    };
    let Some(discovered) = guid_stage(lease, stages, typing, progress, checkpoint).await? else {
        return Ok(None);
    };
    Ok(Some(LateEvidence {
        discovered,
        recovery,
    }))
}

async fn collect_program_evidence(
    lease: &mut ProjectLease<'_>,
    stages: &mut StageInput<'_>,
    before: AnalysisState,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<ProgramEvidence>, EngineError> {
    let Some(early) = early_evidence(lease, stages, &before, progress, checkpoint).await? else {
        return Ok(None);
    };
    let Some(late) = late_evidence(lease, stages, &early.typing, progress, checkpoint).await?
    else {
        return Ok(None);
    };
    Ok(Some(ProgramEvidence {
        before,
        ran: early.ran,
        typing: early.typing,
        tables: early.tables,
        discovered: late.discovered,
        recovery: late.recovery,
    }))
}

struct CompletedProgram {
    path: String,
    reopened: String,
    event: Value,
    timeout: u64,
}

async fn export_checked_program(
    lease: &mut ProjectLease<'_>,
    program: &mut CompletedProgram,
    export: &ExportContext<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    export_started(&program.path, progress, checkpoint)?;
    let target = ExportTarget {
        path: &program.path,
        name: &program.reopened,
        timeout: program.timeout,
    };
    let (result, interrupted) = export_program(lease, export, target, progress, checkpoint).await?;
    program.event["export"] = result;
    if interrupted {
        return interrupted_export(&mut program.event, progress, checkpoint);
    }
    progress.stage = "analysis".into();
    Ok(())
}

async fn finalize_program(
    lease: &mut ProjectLease<'_>,
    mut program: CompletedProgram,
    context: &ProgramContext<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<DeferredProgram>, EngineError> {
    if context.spec.link_guid_candidates {
        close(lease, &program.path).await?;
        let deferred = deferred_program(program);
        checkpoint(progress, deferred.event.clone())?;
        return Ok(Some(deferred));
    }
    if let Some(export) = context.export.as_ref() {
        export_checked_program(lease, &mut program, export, progress, checkpoint).await?;
        close(lease, &program.path).await?;
    } else {
        save_close(lease, &program.path, &program.reopened).await?;
    }
    progress.verified += 1;
    checkpoint(progress, program.event)?;
    Ok(None)
}

struct AnalyzedProgram {
    file: ProgramFile,
    name: String,
    before: AnalysisState,
}

async fn finish_analyzed_program(
    lease: &mut ProjectLease<'_>,
    task: AnalyzedProgram,
    context: &ProgramContext<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<DeferredProgram>, EngineError> {
    let mut stages = analyzed_stage(&task, context);
    let Some(evidence) =
        collect_program_evidence(lease, &mut stages, task.before, progress, checkpoint).await?
    else {
        return Ok(None);
    };
    verified_program_evidence(
        lease,
        ProgramProof {
            path: task.file.path.clone(),
            stages: &stages,
            evidence,
        },
        context,
        progress,
        checkpoint,
    )
    .await
}

struct ProgramProof<'a, 'b> {
    path: String,
    stages: &'a StageInput<'b>,
    evidence: ProgramEvidence,
}

async fn checked_program_readback(
    lease: &mut ProjectLease<'_>,
    verification: &ReadbackContext<'_, '_>,
    evidence: &ProgramEvidence,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<(String, AnalysisState)>, EngineError> {
    let Some(after) = checked_analysis(lease, verification, checkpoint, progress).await? else {
        return Ok(None);
    };
    let (reopened, readback) = save_readback(lease, verification, evidence, &after).await?;
    verify_native_evidence(lease, verification.stage, &reopened, evidence).await?;
    Ok(Some((reopened, readback)))
}

fn verified_completed_program(
    proof: ProgramProof<'_, '_>,
    context: &ProgramContext<'_, '_>,
    reopened: String,
    readback: &AnalysisState,
    progress: &mut Progress,
) -> CompletedProgram {
    proof.evidence.tally(progress);
    let event = proof.evidence.event(proof.stages, readback);
    CompletedProgram {
        path: proof.path,
        reopened,
        event,
        timeout: context.spec.timeout_seconds,
    }
}

fn export_started(
    path: &str,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    progress.stage = "decompile".into();
    checkpoint(progress, json!({"event":"decompile_started","path":path}))
}

fn interrupted_export(
    event: &mut Value,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    event["event"] = json!("program_export_checkpoint");
    checkpoint(progress, event.clone())?;
    Err(EngineError::OutcomeUnknown)
}

async fn verified_program_evidence(
    lease: &mut ProjectLease<'_>,
    proof: ProgramProof<'_, '_>,
    context: &ProgramContext<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<DeferredProgram>, EngineError> {
    let verification = ReadbackContext {
        stage: proof.stages,
        identity: context.imported.get(&proof.path),
        export_requested: context.export.is_some(),
    };
    let Some((reopened, readback)) =
        checked_program_readback(lease, &verification, &proof.evidence, progress, checkpoint)
            .await?
    else {
        return Ok(None);
    };
    let program = verified_completed_program(proof, context, reopened, &readback, progress);
    finalize_program(lease, program, context, progress, checkpoint).await
}

async fn process_program(
    lease: &mut ProjectLease<'_>,
    file: ProgramFile,
    context: &ProgramContext<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<DeferredProgram>, EngineError> {
    let Some((name, before)) =
        open_analyzable_program(lease, &file, context, progress, checkpoint).await?
    else {
        return Ok(None);
    };
    finish_analyzed_program(
        lease,
        AnalyzedProgram { file, name, before },
        context,
        progress,
        checkpoint,
    )
    .await
}

struct LinkContext<'a, 'b, 'c> {
    parent: &'a ProgramContext<'b, 'c>,
    scope_sha256: &'a str,
}

fn relation_summary(progress: &Progress, complete: bool) -> Value {
    json!({"event":"guid_candidate_summary","complete":complete,
        "pairs":progress.guid_candidate_pairs,"relations":progress.guid_candidate_relations,
        "native_import_bindings":progress.native_import_bindings,
        "static_service_observations":progress.static_service_observations,
        "static_service_dependencies":progress.static_service_dependencies,
        "dispatch_relations":progress.dispatch_relations,
        "interface_method_candidates":progress.interface_method_candidates,
        "dispatch_incomplete":progress.dispatch_incomplete,
        "service_evidence_incomplete":progress.service_evidence_incomplete,
        "kind":"candidate_guid_match","resolved_calls":0})
}

fn linking_ready(context: &LinkContext<'_, '_, '_>, count: usize, progress: &Progress) -> bool {
    count == progress.total && progress.firmware_failed == 0 && !*context.parent.cancel.borrow()
}

fn linking_mode(context: &LinkContext<'_, '_, '_>) -> crate::project_relations::LinkMode {
    if context.parent.spec.link_service_evidence {
        crate::project_relations::LinkMode::IncludeServices
    } else {
        crate::project_relations::LinkMode::GuidOnly
    }
}

async fn link_candidate_programs(
    lease: &mut ProjectLease<'_>,
    context: &LinkContext<'_, '_, '_>,
    deferred: &[DeferredProgram],
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    if !linking_ready(context, deferred.len(), progress) {
        return Ok(false);
    }
    let paths = deferred
        .iter()
        .map(|item| item.path.clone())
        .collect::<Vec<_>>();
    let options = crate::project_relations::LinkOptions {
        paths: &paths,
        refresh: &context.parent.spec.refresh_link_paths,
        scope: context.scope_sha256,
        mode: linking_mode(context),
        cancel: context.parent.cancel,
    };
    crate::project_relations::link_scope(lease, options, progress, checkpoint).await
}

fn note_link_completion(
    context: &LinkContext<'_, '_, '_>,
    progress: &mut Progress,
    complete: bool,
) {
    progress.guid_candidate_incomplete = !complete;
    progress.service_evidence_incomplete |= context.parent.spec.link_service_evidence
        && (!complete
            || progress.uefi_typing_incomplete > 0
            || progress.uefi_table_incomplete > 0
            || progress.guid_discovery_incomplete > 0);
}

async fn link_scope_phase(
    lease: &mut ProjectLease<'_>,
    context: &LinkContext<'_, '_, '_>,
    deferred: &[DeferredProgram],
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let complete = link_candidate_programs(lease, context, deferred, progress, checkpoint).await?;
    note_link_completion(context, progress, complete);
    let mut summary = relation_summary(progress, complete);
    if !context.parent.spec.refresh_link_paths.is_empty() {
        summary["full_graph"] = json!(false);
    }
    checkpoint(progress, summary)
}

async fn verify_linked_program(
    lease: &mut ProjectLease<'_>,
    context: &LinkContext<'_, '_, '_>,
    item: &DeferredProgram,
) -> Result<String, EngineError> {
    let reopened = open(lease, &item.path).await?;
    let saved = status(lease, &reopened).await?;
    if reopened != item.name
        || !saved.analyzed
        || item.event["function_count"].as_u64() != Some(saved.functions)
    {
        return Err(EngineError::Rejected(
            "Program identity or function count changed during GUID linking".into(),
        ));
    }
    if let Some(identity) = context.parent.imported.get(&item.path) {
        identity.verify(lease, &item.path, &reopened).await?;
    }
    verify_linked_evidence(lease, context, item, &reopened).await?;
    Ok(reopened)
}

async fn verify_linked_evidence(
    lease: &mut ProjectLease<'_>,
    context: &LinkContext<'_, '_, '_>,
    item: &DeferredProgram,
    reopened: &str,
) -> Result<(), EngineError> {
    verify_evidence(
        lease,
        NativeEvidence {
            path: &item.path,
            name: reopened,
            typing: &item.event["uefi_typing"],
            discovered: &item.event["guid_discovery"],
            tables: &item.event["uefi_tables"],
            timeout: context.parent.spec.timeout_seconds,
        },
    )
    .await
}

struct LinkedExportInput<'a, 'b, 'c, 'd> {
    context: &'a LinkContext<'b, 'c, 'd>,
    item: &'a mut DeferredProgram,
    reopened: &'a str,
}

async fn export_linked_program(
    lease: &mut ProjectLease<'_>,
    input: LinkedExportInput<'_, '_, '_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let Some(export) = input.context.parent.export.as_ref() else {
        return Ok(());
    };
    export_link_started(input.item, progress, checkpoint)?;
    let target = ExportTarget {
        path: &input.item.path,
        name: input.reopened,
        timeout: input.context.parent.spec.timeout_seconds,
    };
    let (result, interrupted) = export_program(lease, export, target, progress, checkpoint).await?;
    input.item.event["export"] = result;
    if interrupted {
        return export_link_unknown(input.item, progress, checkpoint);
    }
    Ok(())
}

async fn complete_linked_program(
    lease: &mut ProjectLease<'_>,
    context: &LinkContext<'_, '_, '_>,
    mut item: DeferredProgram,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    progress.current_program = Some(item.path.clone());
    let reopened = verify_linked_program(lease, context, &item).await?;
    item.event["event"] = json!("program_verified");
    export_linked_program(
        lease,
        LinkedExportInput {
            context,
            item: &mut item,
            reopened: &reopened,
        },
        progress,
        checkpoint,
    )
    .await?;
    close(lease, &item.path).await?;
    progress.verified += 1;
    checkpoint(progress, item.event)
}

async fn link_deferred(
    lease: &mut ProjectLease<'_>,
    context: &LinkContext<'_, '_, '_>,
    deferred: Vec<DeferredProgram>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    link_scope_phase(lease, context, &deferred, progress, checkpoint).await?;
    for item in deferred {
        if *context.parent.cancel.borrow() {
            break;
        }
        complete_linked_program(lease, context, item, progress, checkpoint).await?;
    }
    Ok(())
}

fn scope_incomplete(progress: &Progress) -> bool {
    progress.verified + progress.failed + progress.skipped < progress.total
        || progress.functions_not_attempted > 0
        || progress.recovery_incomplete > 0
        || progress.uefi_typing_incomplete > 0
        || progress.guid_discovery_incomplete > 0
        || progress.uefi_table_incomplete > 0
        || progress.guid_candidate_incomplete
}

fn scope_success(progress: &Progress, cancelled: bool) -> bool {
    !cancelled
        && progress.firmware_failed == 0
        && progress.failed == 0
        && progress.skipped == 0
        && progress.export_incomplete == 0
        && progress.recovery_incomplete == 0
        && progress.uefi_typing_incomplete == 0
        && progress.guid_discovery_incomplete == 0
        && progress.uefi_table_incomplete == 0
        && !progress.guid_candidate_incomplete
        && !progress.dispatch_incomplete
        && !progress.service_evidence_incomplete
}

fn finish_scope(
    progress: &mut Progress,
    spec: &ProjectAnalysisJob,
    cancel: &watch::Receiver<bool>,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Value, EngineError> {
    progress.current_program = None;
    let cancelled = *cancel.borrow() && scope_incomplete(progress);
    progress.stage = if cancelled { "cancelled" } else { "finished" }.into();
    let mut summary = json!({"event":"summary","success":scope_success(progress, cancelled),
        "cancelled":cancelled,"progress":progress,
        "verification":"native analyzed flag and function count survived reopen; not proof of complete recovery"});
    if spec.firmware_sha256.is_some() {
        summary["corpus_complete"] = json!(false);
    }
    checkpoint(progress, summary.clone())?;
    Ok(summary)
}

struct ExecutionContext<'a, 'b> {
    cancel: &'a watch::Receiver<bool>,
    export: &'a Option<ExportContext<'b>>,
}

async fn run_programs(
    lease: &mut ProjectLease<'_>,
    programs: Vec<ProgramFile>,
    context: &ProgramContext<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Vec<DeferredProgram>, EngineError> {
    let mut deferred = Vec::new();
    for file in programs {
        if *context.cancel.borrow() {
            break;
        }
        if let Some(result) = process_program(lease, file, context, progress, checkpoint).await? {
            deferred.push(result);
        }
    }
    Ok(deferred)
}

async fn execute_scope(
    lease: &mut ProjectLease<'_>,
    scope: PreparedScope,
    context: ExecutionContext<'_, '_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let PreparedScope {
        spec,
        imported,
        programs,
        scope_sha256,
    } = scope;
    let owner = ProgramContext {
        spec: &spec,
        cancel: context.cancel,
        imported: &imported,
        export: context.export,
    };
    let deferred = run_programs(lease, programs, &owner, progress, checkpoint).await?;
    let link = LinkContext {
        parent: &owner,
        scope_sha256: &scope_sha256,
    };
    apply_link_phase(lease, &link, deferred, progress, checkpoint).await
}

fn analysis_progress() -> Progress {
    Progress {
        stage: "inventory".into(),
        ..Default::default()
    }
}

fn run_scope_input<'a>(
    spec: &'a ProjectAnalysisJob,
    cancel: &'a watch::Receiver<bool>,
    transfers: Option<&'a Transfers>,
    export: &Option<ExportContext<'a>>,
) -> ScopeInput<'a> {
    ScopeInput {
        spec,
        cancel,
        transfers,
        resume: export.as_ref().and_then(|context| context.resume),
    }
}

async fn apply_link_phase(
    lease: &mut ProjectLease<'_>,
    link: &LinkContext<'_, '_, '_>,
    deferred: Vec<DeferredProgram>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    if link.parent.spec.link_guid_candidates {
        link_deferred(lease, link, deferred, progress, checkpoint).await?;
    }
    Ok(())
}

async fn started_project_scope(
    lease: &mut ProjectLease<'_>,
    input: &ScopeInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    checkpoint(
        progress,
        json!({"event":"inventory_started","folder":input.spec.folder}),
    )?;
    checked_scope_open(lease).await
}

pub(crate) async fn run(
    lease: &mut ProjectLease<'_>,
    spec: &ProjectAnalysisJob,
    cancel: &watch::Receiver<bool>,
    resources: RunResources<'_>,
    mut checkpoint: impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Value, EngineError> {
    let RunResources { export, transfers } = resources;
    let mut progress = analysis_progress();
    let input = run_scope_input(spec, cancel, transfers, &export);
    let scope = match prepare_scope(lease, input, &mut progress, &mut checkpoint).await? {
        Prepared::Ready(scope) => *scope,
        Prepared::Finished(summary) => return Ok(summary),
    };
    let execution = ExecutionContext {
        cancel,
        export: &export,
    };
    execute_scope(lease, scope, execution, &mut progress, &mut checkpoint).await?;
    finish_scope(&mut progress, spec, cancel, &mut checkpoint)
}

fn bounded_error(error: &EngineError) -> String {
    error.to_string().chars().take(512).collect()
}
