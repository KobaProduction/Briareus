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
const MAX_PROGRAMS: usize = 512;
const MAX_FOLDERS: usize = 1024;
const MAX_FILES: usize = 4096;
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
    pub link_guid_candidates: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub link_service_evidence: bool,
    #[serde(default, skip_serializing_if = "disabled")]
    pub reanalyze: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub program_paths: Vec<String>,
    #[serde(default)]
    pub resume_from: Option<String>,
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
        if !valid_path(&self.folder)
            || !(1..=MAX_PROGRAMS).contains(&self.max_programs)
            || !(1..=1800).contains(&self.timeout_seconds)
            || (self.link_service_evidence && !self.link_guid_candidates)
            || self.program_paths.len() > self.max_programs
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

fn valid_path(path: &str) -> bool {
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
    pub(crate) recovery_incomplete: usize,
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

async fn no_open_programs(lease: &mut ProjectLease<'_>) -> Result<bool, EngineError> {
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
            context
                .transfers
                .verify_project_output(&previous["artifact"], path)
                .await
                .unwrap_or(false)
        } else {
            false
        }
    } else {
        false
    };
    let (artifact, interrupted) = if reused {
        progress.reused += 1;
        (
            previous.expect("validated previous checkpoint")["artifact"].clone(),
            false,
        )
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
        return Err(EngineError::Rejected(
            "Project sweep requires no open program handles; save and close them explicitly first"
                .into(),
        ));
    }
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
        return Err(EngineError::Rejected(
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
    for file in programs {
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
            Err(error @ EngineError::Rejected(_)) if lease.confirmed() => {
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
        // Any failure after a program opens stops the sweep rather than
        // discarding a partially analyzed or unsaved handle.
        let before = status(lease, &name).await?;
        let ran = spec.reanalyze || !before.analyzed;
        if ran {
            let value = request(
                lease,
                Method::POST,
                "/run_analysis",
                &[("program", &name)],
                None,
                Duration::from_secs(spec.timeout_seconds),
            )
            .await?;
            if value["success"] != true || value["program"].as_str() != Some(&name) {
                return Err(EngineError::InvalidResponse);
            }
        }
        let mut recovered = 0u64;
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
            let result = request(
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
            .await?;
            if result["success"] != true
                || result["program"].as_str() != Some(&name)
                || result["dry_run"] != false
                || result["evidence_kind"] != evidence_kind
            {
                return Err(EngineError::InvalidResponse);
            }
            recovered = result["created"]
                .as_u64()
                .filter(|n| *n <= 128)
                .ok_or(EngineError::InvalidResponse)?;
            let converged = result["converged"]
                .as_bool()
                .ok_or(EngineError::InvalidResponse)?;
            let bounded = result["bounded"]
                .as_bool()
                .ok_or(EngineError::InvalidResponse)?;
            let rows = result["results"]
                .as_array()
                .ok_or(EngineError::InvalidResponse)?;
            if rows.iter().filter(|v| v["state"] == "created").count() as u64 != recovered {
                return Err(EngineError::InvalidResponse);
            }
            let mut evidence = Vec::new();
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
            progress.recovered_functions += recovered;
            if !converged || bounded {
                progress.recovery_incomplete += 1;
            }
            recovery = json!({"created":recovered,"converged":converged,"bounded":bounded,
                "rejected":rows.iter().filter(|v|v["state"]=="rejected").count(),
                "evidence_kind":evidence_kind,"created_entries":evidence});
            progress.stage = "analysis".into();
        }
        if recover && recovery.is_null() {
            progress.recovery_incomplete += 1;
        }
        let after = status(lease, &name).await?;
        if !after.analyzed {
            return Err(EngineError::Rejected(
                "Native analysis did not report analyzed=true; open program preserved".into(),
            ));
        }
        if (export.is_some() || spec.link_guid_candidates) && !ran && recovered == 0 {
            close(lease, &file.path).await?;
        } else {
            save_close(lease, &file.path, &name).await?;
        }
        let reopened = open(lease, &file.path).await?;
        let readback = status(lease, &reopened).await?;
        if after != readback || reopened != name {
            return Err(EngineError::Rejected("Saved analysis flag or function count differs after reopen; open program preserved".into()));
        }
        if !recovered_entries.is_empty() {
            project_export::verify_entries(lease, &reopened, &recovered_entries).await?;
        }
        let mut event = json!({"event":"program_verified","path":file.path,"name":name,
            "analysis_executed":ran,"native_analyzed_flag":readback.analyzed,
             "function_count":readback.functions,"before_function_count":before.functions,
            "direct_call_recovery":recovery});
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
        let complete = if paths.len() == progress.total && !*cancel.borrow() {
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
        progress.service_evidence_incomplete = spec.link_service_evidence && !complete;
        checkpoint(
            &progress,
            json!({"event":"guid_candidate_summary","complete":complete,
            "pairs":progress.guid_candidate_pairs,"relations":progress.guid_candidate_relations,
            "native_import_bindings":progress.native_import_bindings,
            "static_service_observations":progress.static_service_observations,
            "static_service_dependencies":progress.static_service_dependencies,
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
            || progress.guid_candidate_incomplete);
    progress.stage = if cancelled { "cancelled" } else { "finished" }.into();
    let summary = json!({"event":"summary","success":!cancelled && progress.failed==0 && progress.skipped==0 && progress.export_incomplete==0 && progress.recovery_incomplete==0 && !progress.guid_candidate_incomplete,
        "cancelled":cancelled,"progress":progress,"verification":"native analyzed flag and function count survived reopen; not proof of complete recovery"});
    checkpoint(&progress, summary.clone())?;
    Ok(summary)
}

fn bounded_error(error: &EngineError) -> String {
    error.to_string().chars().take(512).collect()
}
