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
    pub(crate) fn validate(&self) -> Result<(), EngineError> {
        let firmware = match (&self.firmware_workspace_path, &self.firmware_sha256) {
            (None, None) => self.firmware_existing_folder.is_none(),
            (Some(path), Some(sha)) => {
                !path.trim().is_empty()
                    && path.len() <= 4096
                    && crate::firmware_job::valid_sha(sha)
                    && self
                        .firmware_existing_folder
                        .as_deref()
                        .is_none_or(valid_path)
                    && self.folder == "/"
                    && self.program_paths.is_empty()
            }
            _ => false,
        };
        if !firmware
            || (self.repair_compact_pe_mappings && self.firmware_existing_folder.is_none())
            || !valid_path(&self.folder)
            || !(1..=MAX_PROGRAMS).contains(&self.max_programs)
            || !(1..=1800).contains(&self.timeout_seconds)
            || (self.link_service_evidence && !self.link_guid_candidates)
            || ((self.discover_uefi_guids || self.propagate_uefi_tables) && !self.apply_uefi_types)
            || self.program_paths.len() > self.max_programs
            || self.dependency_roots.len() > self.max_programs
            || (self.dependency_job_id.is_some() == self.dependency_roots.is_empty())
            || (self.dependency_job_id.is_none() && self.include_conditional_dependencies)
            || (self.dependency_job_id.is_some()
                && (!self.program_paths.is_empty()
                    || self.firmware_workspace_path.is_some()
                    || self.firmware_existing_folder.is_some()
                    || self.repair_compact_pe_mappings))
            || self
                .dependency_job_id
                .as_ref()
                .is_some_and(|id| Uuid::parse_str(id).is_err())
            || self.dependency_roots.iter().collect::<BTreeSet<_>>().len()
                != self.dependency_roots.len()
            || self.dependency_roots.iter().any(|path| {
                !valid_path(path)
                    || path == "/"
                    || (self.folder != "/" && !path.starts_with(&format!("{}/", self.folder)))
            })
            || self.program_paths.iter().collect::<BTreeSet<_>>().len() != self.program_paths.len()
            || self.program_paths.iter().any(|path| {
                !valid_path(path)
                    || path == "/"
                    || (self.folder != "/" && !path.starts_with(&format!("{}/", self.folder)))
            })
            || self
                .resume_from
                .as_ref()
                .is_some_and(|id| !self.export_c || Uuid::parse_str(id).is_err())
        {
            return Err(EngineError::Invalid(
                "invalid project folder, program limit or analysis timeout",
            ));
        }
        Ok(())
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
pub(crate) fn available(schema: &NativeSchema) -> bool {
    type Parameter = (&'static str, &'static str, &'static str);
    type Contract = (&'static str, &'static str, &'static [Parameter]);
    let contracts: &[Contract] = &[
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
    contracts.iter().all(|(path, method, params)| {
        let found: Vec<_> = schema.tools.iter().filter(|t| t.path == *path).collect();
        matches!(found.as_slice(), [t] if t.method == *method && t.params.len() == params.len()
            && params.iter().all(|(name, kind, source)| t.params.iter().any(|p|
                p.name == *name && p.kind == *kind && p.source == *source)))
    })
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

async fn semantic_candidates(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    verify_only: bool,
    timeout: u64,
    table: bool,
) -> Result<Value, EngineError> {
    let mut v = request(
        lease,
        Method::POST,
        if table {
            "/propagate_firmware_table_types"
        } else {
            "/discover_firmware_guids"
        },
        &[("program", path)],
        Some(Arguments::from_iter([(
            "verify_only".into(),
            json!(verify_only),
        )])),
        Duration::from_secs(timeout),
    )
    .await?;
    if v["success"] != true
        || v["path"] != path
        || v["program"] != name
        || v["verify_only"] != verify_only
        || v["complete"].as_bool().is_none()
        || v["changed"].as_bool().is_none()
    {
        return Err(EngineError::InvalidResponse);
    }
    if v.get("evidence_sha256").is_none() {
        if v["complete"] == false
            && v["changed"] == false
            && v["reason"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 1024)
            && (v.get("bounded").is_none() || v["bounded"] == true)
            && v.get("candidate_count")
                .is_none_or(|n| n.as_u64().is_some_and(|n| n <= 2048))
        {
            return Ok(v);
        }
        return Err(EngineError::InvalidResponse);
    }
    let limit = if table { 128 } else { 2048 };
    let count = |key: &str| {
        v[key]
            .as_u64()
            .filter(|n| *n <= limit)
            .ok_or(EngineError::InvalidResponse)
    };
    let total = count("candidate_count")?;
    let typed = count("typed_count")?;
    let blocked = count("blocked_count")?;
    let eligible = count("eligible_count")?;
    let created = count("created_count")?;
    if typed + blocked + eligible != total
        || created > typed
        || v["changed"] != json!(created > 0)
        || (verify_only && created != 0)
        || (!verify_only && eligible != 0)
        || v["complete"] != json!(blocked == 0 && eligible == 0)
        || if table {
            v["runtime_verified"] != false || v["evidence_kind"] != "native_entry_ssa_table_pointer"
        } else {
            v["bounded"] != false
                || v["resolved_calls"] != 0
                || v["evidence_kind"] != "known_guid_bytes_with_native_data_reference"
                || !v["database_sha256"]
                    .as_str()
                    .is_some_and(crate::firmware_job::valid_sha)
        }
        || !v["evidence_sha256"]
            .as_str()
            .is_some_and(crate::firmware_job::valid_sha)
        || v["samples"].as_array().is_none_or(|rows| {
            rows.len() > 16
                || rows.len() as u64 > total
                || rows
                    .iter()
                    .any(|row| !row.is_object() || row.to_string().len() > 2048)
        })
    {
        return Err(EngineError::InvalidResponse);
    }
    // Keep the journal bounded at corpus scale. The full digest covers the
    // native candidate plan; the native listing is the analytical owner.
    v["samples"]
        .as_array_mut()
        .expect("verified array")
        .truncate(1);
    Ok(v)
}

async fn verify_semantic_candidates(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    prior: &Value,
    timeout: u64,
    table: bool,
) -> Result<(), EngineError> {
    if prior.get("evidence_sha256").is_some() {
        let v = semantic_candidates(lease, path, name, true, timeout, table).await?;
        if [
            "evidence_sha256",
            "database_sha256",
            "candidate_count",
            "typed_count",
            "blocked_count",
            "eligible_count",
            "complete",
        ]
        .iter()
        .any(|k| v[*k] != prior[*k])
        {
            return Err(EngineError::Rejected(if table {
                "Native table evidence changed after save/reopen; open program preserved".into()
            } else {
                "Native GUID evidence changed after save/reopen; open program preserved".into()
            }));
        }
    }
    Ok(())
}

async fn guid_discovery(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    verify: bool,
    timeout: u64,
) -> Result<Value, EngineError> {
    semantic_candidates(lease, path, name, verify, timeout, false).await
}
async fn verify_guid_discovery(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    prior: &Value,
    timeout: u64,
) -> Result<(), EngineError> {
    verify_semantic_candidates(lease, path, name, prior, timeout, false).await
}

async fn uefi_typing(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    verify_only: bool,
    timeout_seconds: u64,
) -> Result<Value, EngineError> {
    let v = request(
        lease,
        Method::POST,
        "/apply_firmware_uefi_types",
        &[("program", path)],
        Some(Arguments::from_iter([(
            "verify_only".into(),
            json!(verify_only),
        )])),
        Duration::from_secs(timeout_seconds),
    )
    .await?;
    if v["success"] != true
        || v["path"] != path
        || v["program"] != name
        || v["verify_only"] != verify_only
        || v["changed"].as_bool().is_none()
    {
        return Err(EngineError::InvalidResponse);
    }
    match (
        v["complete"].as_bool(),
        v["state"].as_str(),
        v["changed"].as_bool(),
    ) {
        (Some(false), Some("unresolved"), Some(false))
            if v["reason"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 1024) => {}
        (Some(true), Some(state), Some(changed))
            if (verify_only && state == "verified" && !changed
                || !verify_only
                    && ((state == "applied" && changed)
                        || (state == "already_typed" && !changed)))
                && v["entry_abi_verified"] == true
                && v["service_call_abi_verified"] == false
                && v["signature_sha256"]
                    .as_str()
                    .is_some_and(crate::firmware_job::valid_sha)
                && v["evidence"].is_object() => {}
        _ => return Err(EngineError::InvalidResponse),
    }
    Ok(v)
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
    request(lease, Method::GET, path, query, None, METADATA_TIMEOUT).await
}

pub(crate) async fn request(
    lease: &mut ProjectLease<'_>,
    method: Method,
    path: &str,
    query: &[(&str, &str)],
    body: Option<Arguments>,
    timeout: Duration,
) -> Result<Value, EngineError> {
    let result = lease
        .job_request(&NativeRequest {
            method,
            path: path.into(),
            query: query
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body,
            timeout,
        })
        .await?;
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

async fn inventory(
    lease: &mut ProjectLease<'_>,
    spec: &ProjectAnalysisJob,
    cancel: &watch::Receiver<bool>,
) -> Result<Option<(Vec<ProgramFile>, usize)>, EngineError> {
    let mut folders = BTreeSet::from([spec.folder.clone()]);
    let mut visited = BTreeSet::new();
    let mut files = BTreeMap::new();
    let mut non_program = 0;
    while let Some(folder) = folders.pop_first() {
        if *cancel.borrow() {
            return Ok(None);
        }
        if !visited.insert(folder.clone()) || visited.len() > MAX_FOLDERS {
            return Err(EngineError::Invalid(
                "project folder inventory exceeds bounds",
            ));
        }
        let result = get(lease, "/list_project_files", &[("folder", &folder)]).await?;
        if result["current_folder"].as_str() != Some(&folder) {
            return Err(EngineError::InvalidResponse);
        }
        for sub in result["folders"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?
        {
            let path = child(&folder, sub.as_str().ok_or(EngineError::InvalidResponse)?)?;
            if !folders.insert(path) || visited.len() + folders.len() > MAX_FOLDERS {
                return Err(EngineError::Invalid(
                    "duplicate or excessive project folders",
                ));
            }
        }
        for file in result["files"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?
        {
            let path = child(
                &folder,
                file["name"].as_str().ok_or(EngineError::InvalidResponse)?,
            )?;
            if file["path"].as_str() != Some(&path) {
                return Err(EngineError::InvalidResponse);
            }
            let kind = file["content_type"]
                .as_str()
                .ok_or(EngineError::InvalidResponse)?;
            let entry = if kind == "Program" {
                Some(ProgramFile {
                    path: path.clone(),
                    version: file["version"]
                        .as_i64()
                        .ok_or(EngineError::InvalidResponse)?,
                    read_only: file["is_read_only"]
                        .as_bool()
                        .ok_or(EngineError::InvalidResponse)?,
                })
            } else {
                non_program += 1;
                None
            };
            if files.insert(path, entry).is_some() || files.len() > MAX_FILES {
                return Err(EngineError::Invalid("duplicate or excessive project files"));
            }
        }
    }
    let mut programs: Vec<_> = files.into_values().flatten().collect();
    if !spec.program_paths.is_empty() {
        let selected: BTreeSet<_> = spec.program_paths.iter().collect();
        programs.retain(|p| selected.contains(&p.path));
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
    Ok(Some((programs, non_program)))
}

pub(crate) async fn no_open_programs(lease: &mut ProjectLease<'_>) -> Result<bool, EngineError> {
    let value = get(lease, "/list_open_programs", &[]).await?;
    Ok(value["programs"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?
        .is_empty())
}

pub(crate) async fn open(lease: &mut ProjectLease<'_>, path: &str) -> Result<String, EngineError> {
    let result = get(
        lease,
        "/open_program",
        &[("path", path), ("auto_analyze", "false")],
    )
    .await?;
    if result["success"] != true || result["path"].as_str() != Some(path) {
        return Err(EngineError::InvalidResponse);
    }
    let name = result["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(EngineError::InvalidResponse)?;
    let opened = get(lease, "/list_open_programs", &[]).await?;
    let list = opened["programs"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if list.len() != 1
        || list[0]["path"].as_str() != Some(path)
        || list[0]["name"].as_str() != Some(name)
    {
        return Err(EngineError::Rejected(
            "Native program selection could not be verified; existing handles preserved".into(),
        ));
    }
    Ok(name.into())
}

#[derive(PartialEq, Eq)]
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

pub(crate) async fn close(lease: &mut ProjectLease<'_>, path: &str) -> Result<(), EngineError> {
    let closed = request(
        lease,
        Method::POST,
        "/close_program",
        &[],
        Some(Arguments::from_iter([
            ("name".into(), json!(path)),
            ("save".into(), json!(true)),
        ])),
        METADATA_TIMEOUT,
    )
    .await?;
    if closed["closed_count"].as_u64() != Some(1) || !no_open_programs(lease).await? {
        return Err(EngineError::Rejected(
            "Program release not verified; refusing to continue".into(),
        ));
    }
    Ok(())
}

// Only a complete native rejection is eligible for local failure recovery.
// Save rather than discard possible partial analysis; if ownership, idle
// state, save, or reopen cannot be proven, retain the handle and stop.
async fn preserve_failed_program(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    stage: &str,
    error: &EngineError,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let handles = get(lease, "/list_open_programs", &[]).await?;
    if !matches!(handles["programs"].as_array().map(Vec::as_slice),
        Some([row]) if row["path"] == path && row["name"] == name)
    {
        return Err(EngineError::Rejected(
            "Failed program ownership could not be verified; handles preserved".into(),
        ));
    }
    let before = status(lease, name).await?;
    save_close(lease, path, name).await?;
    let reopened = open(lease, path).await?;
    let after = status(lease, &reopened).await?;
    if reopened != name || before != after {
        return Err(EngineError::Rejected(
            "Failed program state differs after save/reopen; handle preserved".into(),
        ));
    }
    close(lease, path).await?;
    progress.failed += 1;
    checkpoint(
        progress,
        json!({
            "event":"program_failed", "path":path, "failed_stage":stage,
            "reason":bounded_error(error), "partial_state_saved_verified":true,
            "native_analyzed_flag":after.analyzed, "function_count":after.functions,
            "analysis_complete":false
        }),
    )?;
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

async fn export_program(
    lease: &mut ProjectLease<'_>,
    context: &ExportContext<'_>,
    path: &str,
    name: &str,
    timeout: u64,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(Value, bool), EngineError> {
    let identity = project_export::identity(lease, path, name).await?;
    let previous = context.resume.and_then(|plan| plan.programs.get(path));
    let reused = if let Some(previous) = previous {
        if identity["resume_identity_verified"] == true
            && previous["identity"] == identity
            && previous["artifact"]["coverage"]["complete"] == true
            && previous["artifact"]["coverage"]["inventory_sha256"].as_str()
                == Some(&project_export::current_inventory_digest(lease, name).await?)
        {
            project_export::verify_complete_export(
                context.transfers,
                path,
                &identity,
                &previous["artifact"],
            )
            .await
            .is_ok()
        } else {
            false
        }
    } else {
        false
    };
    let (artifact, interrupted) = if reused {
        progress.reused += 1;
        let mut artifact = previous.expect("validated previous checkpoint")["artifact"].clone();
        artifact["readback_verified"] = json!(true);
        (artifact, false)
    } else {
        let outcome = project_export::export(
            lease,
            project_export::ExportRequest {
                transfers: context.transfers,
                job: context.job_id,
                path,
                identity: &identity,
                timeout,
                remaining_bytes: project_export::MAX_JOB_EXPORT_BYTES
                    .saturating_sub(progress.export_bytes),
                cancel: context.cancel,
                previous,
            },
            |event| checkpoint(progress, event),
        )
        .await?;
        (outcome.manifest, outcome.interrupted)
    };
    progress.export_bytes = progress
        .export_bytes
        .checked_add(
            artifact["size_bytes"]
                .as_u64()
                .ok_or(EngineError::InvalidResponse)?,
        )
        .filter(|n| *n <= project_export::MAX_JOB_EXPORT_BYTES)
        .ok_or_else(|| {
            EngineError::Rejected("Project export exceeds total artifact budget".into())
        })?;
    let coverage = &artifact["coverage"];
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
    if coverage["complete"] == true {
        progress.export_complete += 1;
    } else {
        progress.export_incomplete += 1;
    }
    Ok((
        json!({"identity":identity,"artifact":artifact,"reused":reused}),
        interrupted,
    ))
}

pub(crate) async fn run(
    lease: &mut ProjectLease<'_>,
    spec: &ProjectAnalysisJob,
    cancel: &watch::Receiver<bool>,
    export: Option<ExportContext<'_>>,
    transfers: Option<&Transfers>,
    mut checkpoint: impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Value, EngineError> {
    let mut progress = Progress {
        stage: "inventory".into(),
        ..Default::default()
    };
    checkpoint(
        &progress,
        json!({"event":"inventory_started","folder":spec.folder}),
    )?;
    // Do not close caller-owned handles or mix a sweep with unsaved edits.
    if !no_open_programs(lease).await? {
        return Err(EngineError::CallerRejected(
            "Project sweep requires no open program handles; save and close them explicitly first"
                .into(),
        ));
    }
    let mut scoped = spec.clone();
    let mut imported = BTreeMap::new();
    if let Some(digest) = &spec.firmware_sha256 {
        let paths = crate::firmware_job::import(
            lease,
            transfers.ok_or(EngineError::Configuration)?,
            spec,
            cancel,
            &mut progress,
            &mut checkpoint,
        )
        .await?;
        if paths.is_empty() || *cancel.borrow() {
            let cancelled = *cancel.borrow();
            progress.stage = if cancelled { "cancelled" } else { "finished" }.into();
            let summary = json!({"event":"summary","success":false,"cancelled":cancelled,
                "progress":progress,"corpus_complete":false});
            checkpoint(&progress, summary.clone())?;
            return Ok(summary);
        }
        scoped.folder = spec
            .firmware_existing_folder
            .clone()
            .unwrap_or_else(|| crate::firmware_job::folder(digest));
        scoped.program_paths = paths.keys().cloned().collect();
        imported = paths;
    }
    let spec = &scoped;
    let Some((programs, non_program)) = inventory(lease, spec, cancel).await? else {
        progress.stage = "cancelled".into();
        let summary = json!({"event":"summary","success":false,"cancelled":true,
            "progress":progress,"inventory_complete":false});
        checkpoint(&progress, summary.clone())?;
        return Ok(summary);
    };
    if programs.is_empty() {
        return Err(EngineError::Invalid(
            "No programs in selected project scope",
        ));
    }
    let bytes = serde_json::to_vec(&programs).map_err(|_| EngineError::InvalidResponse)?;
    progress.total = programs.len();
    progress.non_program_files = non_program;
    progress.inventory_sha256 = Some(format!("{:x}", Sha256::digest(&bytes)));
    let scope: Vec<_> = programs.iter().map(|p| &p.path).collect();
    let scope_sha256 = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&scope).map_err(|_| EngineError::InvalidResponse)?)
    );
    if export
        .as_ref()
        .and_then(|c| c.resume)
        .is_some_and(|r| r.scope_sha256 != scope_sha256)
    {
        return Err(EngineError::CallerRejected(
            "Project scope changed since the selected resume checkpoint".into(),
        ));
    }
    progress.stage = "analysis".into();
    checkpoint(
        &progress,
        json!({"event":"inventory","programs":programs,"non_program_files":non_program,
        "inventory_sha256":progress.inventory_sha256,"scope_sha256":scope_sha256}),
    )?;
    let mut deferred = Vec::new();
    'program: for file in programs {
        // Cooperative cancellation deliberately waits for the current program's
        // save/readback. A native request timeout still fences the worker.
        if *cancel.borrow() {
            break;
        }
        progress.current_program = Some(file.path.clone());
        checkpoint(
            &progress,
            json!({"event":"program_started","path":file.path}),
        )?;
        if file.read_only {
            progress.skipped += 1;
            checkpoint(
                &progress,
                json!({"event":"program_skipped","path":file.path,"reason":"read_only"}),
            )?;
            continue;
        }
        let name = match open(lease, &file.path).await {
            Ok(name) => name,
            Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
                if lease.confirmed() =>
            {
                if !no_open_programs(lease).await? {
                    return Err(error);
                }
                progress.failed += 1;
                checkpoint(
                    &progress,
                    json!({"event":"program_failed","path":file.path,"reason":bounded_error(&error)}),
                )?;
                continue;
            }
            Err(error) => return Err(error),
        };
        // Unknown outcomes, failed saves and unverified ownership stop the
        // sweep. Confirmed local rejections can preserve partial state and
        // continue independent programs after verified close/reopen.
        if let Some(identity) = imported.get(&file.path) {
            identity.verify(lease, &file.path, &name).await?;
        }
        if imported
            .get(&file.path)
            .is_some_and(|i| !i.native_mapping_verified)
        {
            close(lease, &file.path).await?;
            progress.firmware_mapping_unavailable += 1;
            progress.skipped += 1;
            checkpoint(
                &progress,
                json!({"event":"program_skipped","path":file.path,
                "reason":"no_initialized_executable_mapping","provenance_verified":true}),
            )?;
            continue;
        }
        let before = status(lease, &name).await?;
        if before.analyzed && imported.get(&file.path).is_some_and(|i| i.mapping_repaired) {
            return Err(EngineError::Rejected(
                "Repaired mapping retained stale analyzed state; open program preserved".into(),
            ));
        }
        let ran = spec.reanalyze || !before.analyzed;
        if ran {
            let value = match request(
                lease,
                Method::POST,
                "/run_analysis",
                &[("program", &name)],
                None,
                Duration::from_secs(spec.timeout_seconds),
            )
            .await
            {
                Ok(value) => value,
                Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
                    if lease.confirmed() =>
                {
                    preserve_failed_program(
                        lease,
                        &file.path,
                        &name,
                        "analysis",
                        &error,
                        &mut progress,
                        &mut checkpoint,
                    )
                    .await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if value["success"] != true || value["program"].as_str() != Some(&name) {
                return Err(EngineError::InvalidResponse);
            }
        }
        let mut typing = Value::Null;
        if spec.apply_uefi_types && !*cancel.borrow() {
            progress.stage = "uefi_typing".into();
            checkpoint(
                &progress,
                json!({"event":"uefi_typing_started","path":file.path}),
            )?;
            typing = match uefi_typing(lease, &file.path, &name, false, spec.timeout_seconds).await
            {
                Ok(v) => v,
                Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
                    if lease.confirmed() =>
                {
                    progress.uefi_typing_incomplete += 1;
                    preserve_failed_program(
                        lease,
                        &file.path,
                        &name,
                        "uefi_typing",
                        &error,
                        &mut progress,
                        &mut checkpoint,
                    )
                    .await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if typing["complete"] != true {
                progress.uefi_typing_incomplete += 1;
            }
            progress.stage = "analysis".into();
        } else if spec.apply_uefi_types {
            progress.uefi_typing_incomplete += 1;
        }
        let mut tables = Value::Null;
        if spec.propagate_uefi_tables && typing["complete"] == true && !*cancel.borrow() {
            progress.stage = "uefi_table_propagation".into();
            checkpoint(
                &progress,
                json!({"event":"uefi_table_propagation_started","path":file.path}),
            )?;
            tables = match semantic_candidates(
                lease,
                &file.path,
                &name,
                false,
                spec.timeout_seconds,
                true,
            )
            .await
            {
                Ok(v) => v,
                Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
                    if lease.confirmed() =>
                {
                    progress.uefi_table_incomplete += 1;
                    preserve_failed_program(
                        lease,
                        &file.path,
                        &name,
                        "uefi_table_propagation",
                        &error,
                        &mut progress,
                        &mut checkpoint,
                    )
                    .await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            progress.stage = "analysis".into();
        }
        if spec.propagate_uefi_tables && tables["complete"] != true {
            progress.uefi_table_incomplete += 1;
        }
        let mut recovered = 0u64;
        let mut decoded_entries = 0u64;
        let mut unresolved_entries = 0u64;
        let mut recovery = Value::Null;
        let recover = spec.recover_direct_calls || spec.recover_functions;
        let evidence_kind = if spec.recover_functions {
            "native_function_evidence"
        } else {
            "decoded_direct_call"
        };
        let recovery_endpoint = if spec.recover_functions {
            "/recover_evidenced_functions"
        } else {
            "/recover_direct_call_functions"
        };
        let mut recovered_entries = BTreeSet::new();
        if recover && !*cancel.borrow() {
            progress.stage = "recover_direct_calls".into();
            checkpoint(
                &progress,
                json!({"event":"recovery_started","path":file.path}),
            )?;
            let mut evidence = Vec::new();
            let mut rounds = 0;
            let mut rejected = 0;
            let mut converged = false;
            let mut bounded = false;
            for _ in 0..MAX_RECOVERY_ROUNDS {
                let result = match request(
                    lease,
                    Method::POST,
                    recovery_endpoint,
                    &[("program", &name)],
                    Some(Arguments::from_iter([
                        ("dry_run".into(), json!(false)),
                        ("max_candidates".into(), json!(128)),
                        ("max_passes".into(), json!(4)),
                    ])),
                    Duration::from_secs(spec.timeout_seconds),
                )
                .await
                {
                    Ok(value) => value,
                    Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
                        if lease.confirmed() =>
                    {
                        preserve_failed_program(
                            lease,
                            &file.path,
                            &name,
                            "recovery",
                            &error,
                            &mut progress,
                            &mut checkpoint,
                        )
                        .await?;
                        continue 'program;
                    }
                    Err(error) => return Err(error),
                };
                if result["success"] != true
                    || result["program"].as_str() != Some(&name)
                    || result["dry_run"] != false
                    || result["evidence_kind"] != evidence_kind
                {
                    return Err(EngineError::InvalidResponse);
                }
                let created = result["created"]
                    .as_u64()
                    .filter(|n| *n <= 128)
                    .ok_or(EngineError::InvalidResponse)?;
                converged = result["converged"]
                    .as_bool()
                    .ok_or(EngineError::InvalidResponse)?;
                bounded = result["bounded"]
                    .as_bool()
                    .ok_or(EngineError::InvalidResponse)?;
                let rows = result["results"]
                    .as_array()
                    .ok_or(EngineError::InvalidResponse)?;
                let decoded = result
                    .get("decoded_entries")
                    .map_or(Some(0), Value::as_u64)
                    .filter(|n| *n <= created)
                    .ok_or(EngineError::InvalidResponse)?;
                let unresolved = result
                    .get("unresolved_entries")
                    .map_or(Some(0), Value::as_u64)
                    .filter(|n| *n <= 128)
                    .ok_or(EngineError::InvalidResponse)?;
                if (converged && (bounded || unresolved > 0))
                    || (!spec.recover_functions && decoded > 0)
                    || rows.len() > 128
                    || rows
                        .iter()
                        .any(|row| !matches!(row["state"].as_str(), Some("created" | "rejected")))
                {
                    return Err(EngineError::InvalidResponse);
                }
                decoded_entries += decoded;
                unresolved_entries += unresolved;
                if rows.iter().filter(|v| v["state"] == "created").count() as u64 != created {
                    return Err(EngineError::InvalidResponse);
                }
                for row in rows.iter().filter(|v| v["state"] == "created") {
                    let selector = project_export::selector(row)?;
                    if !recovered_entries.insert(selector.clone()) {
                        return Err(EngineError::InvalidResponse);
                    }
                    let kind = row["evidence_kind"]
                        .as_str()
                        .unwrap_or("decoded_direct_call");
                    if !matches!(
                        kind,
                        "decoded_direct_call"
                            | "typed_function_pointer"
                            | "native_computed_call_reference"
                            | "native_external_entry_point"
                            | "native_typed_pointer_store"
                    ) || (!spec.recover_functions && kind != "decoded_direct_call")
                    {
                        return Err(EngineError::InvalidResponse);
                    }
                    let source = row["source"]
                        .as_str()
                        .or_else(|| row["caller"].as_str())
                        .filter(|s| !s.is_empty() && s.len() <= 512)
                        .ok_or(EngineError::InvalidResponse)?;
                    evidence.push(json!({"entry":selector,"source":source,"evidence_kind":kind}));
                }
                recovered += created;
                rejected += rows.iter().filter(|v| v["state"] == "rejected").count();
                rounds += 1;
                if converged || !bounded || created == 0 || *cancel.borrow() {
                    break;
                }
            }
            if !converged || bounded {
                progress.recovery_incomplete += 1;
            }
            recovery = json!({"created":recovered,"converged":converged,"bounded":bounded,
                "rejected":rejected,"rounds":rounds,"decoded_entries":decoded_entries,"unresolved_entries":unresolved_entries,
                "evidence_kind":evidence_kind,"created_entries":evidence});
            progress.stage = "analysis".into();
        }
        if recover && recovery.is_null() {
            progress.recovery_incomplete += 1;
        }
        let mut discovered = Value::Null;
        if spec.discover_uefi_guids && typing["complete"] == true && !*cancel.borrow() {
            progress.stage = "guid_discovery".into();
            checkpoint(
                &progress,
                json!({"event":"guid_discovery_started","path":file.path}),
            )?;
            discovered =
                match guid_discovery(lease, &file.path, &name, false, spec.timeout_seconds).await {
                    Ok(v) => v,
                    Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_)))
                        if lease.confirmed() =>
                    {
                        progress.guid_discovery_incomplete += 1;
                        preserve_failed_program(
                            lease,
                            &file.path,
                            &name,
                            "guid_discovery",
                            &error,
                            &mut progress,
                            &mut checkpoint,
                        )
                        .await?;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
            progress.stage = "analysis".into();
        }
        if spec.discover_uefi_guids && discovered["complete"] != true {
            progress.guid_discovery_incomplete += 1;
        }
        let after = status(lease, &name).await?;
        if !after.analyzed {
            preserve_failed_program(
                lease,
                &file.path,
                &name,
                "analysis_readback",
                &EngineError::Rejected("Native analysis did not report analyzed=true".into()),
                &mut progress,
                &mut checkpoint,
            )
            .await?;
            continue;
        }
        if (export.is_some() || spec.link_guid_candidates)
            && !ran
            && recovered == 0
            && typing["changed"] != true
            && discovered["changed"] != true
            && tables["changed"] != true
        {
            close(lease, &file.path).await?;
        } else {
            save_close(lease, &file.path, &name).await?;
        }
        let reopened = open(lease, &file.path).await?;
        let readback = status(lease, &reopened).await?;
        if after != readback || reopened != name {
            return Err(EngineError::Rejected("Saved analysis flag or function count differs after reopen; open program preserved".into()));
        }
        if let Some(identity) = imported.get(&file.path) {
            identity.verify(lease, &file.path, &reopened).await?;
        }
        verify_uefi_typing(lease, &file.path, &reopened, &typing, spec.timeout_seconds).await?;
        verify_guid_discovery(
            lease,
            &file.path,
            &reopened,
            &discovered,
            spec.timeout_seconds,
        )
        .await?;
        if discovered.get("evidence_sha256").is_some() {
            progress.guid_discovery_typed +=
                discovered["typed_count"].as_u64().expect("verified count");
            progress.guid_discovery_created += discovered["created_count"]
                .as_u64()
                .expect("verified count");
            progress.guid_discovery_blocked += discovered["blocked_count"]
                .as_u64()
                .expect("verified count");
            if discovered["complete"] == true {
                progress.guid_discovery_verified += 1;
            }
        }
        verify_semantic_candidates(
            lease,
            &file.path,
            &reopened,
            &tables,
            spec.timeout_seconds,
            true,
        )
        .await?;
        if tables.get("evidence_sha256").is_some() {
            progress.uefi_table_created +=
                tables["created_count"].as_u64().expect("verified count");
            if tables["complete"] == true {
                progress.uefi_table_verified += 1;
            }
        }
        if typing["complete"] == true {
            progress.uefi_typing_verified += 1;
            if typing["changed"] == true {
                progress.uefi_typing_changed += 1;
            }
        }
        if !recovered_entries.is_empty() {
            project_export::verify_entries(lease, &reopened, &recovered_entries).await?;
            progress.recovered_functions += recovered;
            progress.recovery_decoded_entries += decoded_entries;
        }
        let mut event = json!({"event":"program_verified","path":file.path,"name":name,
            "analysis_executed":ran,"native_analyzed_flag":readback.analyzed,
             "function_count":readback.functions,"before_function_count":before.functions,
            "direct_call_recovery":recovery});
        if spec.apply_uefi_types {
            event["uefi_typing"] = typing;
        }
        if spec.discover_uefi_guids {
            event["guid_discovery"] = discovered;
        }
        if spec.propagate_uefi_tables {
            event["uefi_tables"] = tables;
        }
        if spec.link_guid_candidates {
            close(lease, &file.path).await?;
            event["event"] = json!("program_analysis_verified");
            checkpoint(&progress, event.clone())?;
            deferred.push((file.path, reopened, event));
            continue;
        }
        if let Some(context) = &export {
            progress.stage = "decompile".into();
            checkpoint(
                &progress,
                json!({"event":"decompile_started","path":file.path}),
            )?;
            let (result, interrupted) = export_program(
                lease,
                context,
                &file.path,
                &reopened,
                spec.timeout_seconds,
                &mut progress,
                &mut checkpoint,
            )
            .await?;
            event["export"] = result;
            if interrupted {
                // Save/reopen already proved the database identity. Retain
                // completed C rows, but never claim the native call stopped.
                event["event"] = json!("program_export_checkpoint");
                checkpoint(&progress, event)?;
                return Err(EngineError::OutcomeUnknown);
            }
            progress.stage = "analysis".into();
        }
        // Keep the re-opened program unchanged after exporting C. Explicit
        // close(save=true) protects unexpected changes without creating an
        // unnecessary extra saved version.
        if export.is_some() {
            close(lease, &file.path).await?;
        } else {
            save_close(lease, &file.path, &reopened).await?;
        }
        progress.verified += 1;
        checkpoint(&progress, event)?;
    }
    if spec.link_guid_candidates {
        let paths: Vec<_> = deferred.iter().map(|(path, _, _)| path.clone()).collect();
        let complete = if paths.len() == progress.total
            && progress.firmware_failed == 0
            && !*cancel.borrow()
        {
            crate::project_relations::link_scope(
                lease,
                &paths,
                &scope_sha256,
                spec.link_service_evidence,
                cancel,
                &mut progress,
                &mut checkpoint,
            )
            .await?
        } else {
            false
        };
        progress.guid_candidate_incomplete = !complete;
        progress.service_evidence_incomplete |= spec.link_service_evidence
            && (!complete
                || progress.uefi_typing_incomplete > 0
                || progress.uefi_table_incomplete > 0
                || progress.guid_discovery_incomplete > 0);
        checkpoint(
            &progress,
            json!({"event":"guid_candidate_summary","complete":complete,
            "pairs":progress.guid_candidate_pairs,"relations":progress.guid_candidate_relations,
            "native_import_bindings":progress.native_import_bindings,
            "static_service_observations":progress.static_service_observations,
            "static_service_dependencies":progress.static_service_dependencies,"dispatch_relations":progress.dispatch_relations,"interface_method_candidates":progress.interface_method_candidates,
            "dispatch_incomplete":progress.dispatch_incomplete,
            "service_evidence_incomplete":progress.service_evidence_incomplete,"kind":"candidate_guid_match","resolved_calls":0}),
        )?;
        for (path, name, mut event) in deferred {
            if *cancel.borrow() {
                break;
            }
            progress.current_program = Some(path.clone());
            let reopened = open(lease, &path).await?;
            let saved = status(lease, &reopened).await?;
            if reopened != name
                || !saved.analyzed
                || event["function_count"].as_u64() != Some(saved.functions)
            {
                return Err(EngineError::Rejected(
                    "Program identity or function count changed during GUID linking".into(),
                ));
            }
            if let Some(identity) = imported.get(&path) {
                identity.verify(lease, &path, &reopened).await?;
            }
            verify_uefi_typing(
                lease,
                &path,
                &reopened,
                &event["uefi_typing"],
                spec.timeout_seconds,
            )
            .await?;
            verify_guid_discovery(
                lease,
                &path,
                &reopened,
                &event["guid_discovery"],
                spec.timeout_seconds,
            )
            .await?;
            verify_semantic_candidates(
                lease,
                &path,
                &reopened,
                &event["uefi_tables"],
                spec.timeout_seconds,
                true,
            )
            .await?;
            event["event"] = json!("program_verified");
            if let Some(context) = &export {
                progress.stage = "decompile".into();
                checkpoint(&progress, json!({"event":"decompile_started","path":path}))?;
                let (result, interrupted) = export_program(
                    lease,
                    context,
                    &path,
                    &reopened,
                    spec.timeout_seconds,
                    &mut progress,
                    &mut checkpoint,
                )
                .await?;
                event["export"] = result;
                if interrupted {
                    event["event"] = json!("program_export_checkpoint");
                    checkpoint(&progress, event)?;
                    return Err(EngineError::OutcomeUnknown);
                }
            }
            close(lease, &path).await?;
            progress.verified += 1;
            checkpoint(&progress, event)?;
        }
    }
    progress.current_program = None;
    let cancelled = *cancel.borrow()
        && (progress.verified + progress.failed + progress.skipped < progress.total
            || progress.functions_not_attempted > 0
            || progress.recovery_incomplete > 0
            || progress.uefi_typing_incomplete > 0
            || progress.guid_discovery_incomplete > 0
            || progress.uefi_table_incomplete > 0
            || progress.guid_candidate_incomplete);
    progress.stage = if cancelled { "cancelled" } else { "finished" }.into();
    let summary = json!({"event":"summary","success":!cancelled && progress.firmware_failed==0 && progress.failed==0 && progress.skipped==0 && progress.export_incomplete==0 && progress.recovery_incomplete==0 && progress.uefi_typing_incomplete==0 && progress.guid_discovery_incomplete==0 && progress.uefi_table_incomplete==0 && !progress.guid_candidate_incomplete && !progress.dispatch_incomplete && !progress.service_evidence_incomplete,
        "cancelled":cancelled,"progress":progress,"verification":"native analyzed flag and function count survived reopen; not proof of complete recovery"});
    let mut summary = summary;
    if spec.firmware_sha256.is_some() {
        summary["corpus_complete"] = json!(false);
    }
    checkpoint(&progress, summary.clone())?;
    Ok(summary)
}

fn bounded_error(error: &EngineError) -> String {
    error.to_string().chars().take(512).collect()
}
