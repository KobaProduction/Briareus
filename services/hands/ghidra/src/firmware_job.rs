//! One staged firmware source, one exclusive project lease, durable per-section
//! checkpoints. Native loader provenance is required for every selected program.
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use crate::{
    engine::EngineError,
    project_analysis::{self, Progress},
    projects::ProjectLease,
    transfer::{StageUpload, Transfers, cleanup_stage, upload_stage},
};

pub(crate) fn valid_sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn folder(digest: &str) -> String {
    format!("/firmware/{}/{}", &digest[..32], &digest[32..])
}

fn program_path(digest: &str, section: &str) -> String {
    let key = format!("{:x}", Sha256::digest(section.as_bytes()));
    format!("{}/{}/module-{}", folder(digest), &key[..32], &key[32..])
}

#[derive(Default)]
struct InventoryPlan {
    paths: BTreeSet<String>,
    total_bytes: u64,
    modules: BTreeMap<String, String>,
}

fn section_path(row: &Value) -> Result<&str, EngineError> {
    row["path"]
        .as_str()
        .filter(|path| {
            path.starts_with('/')
                && path.len() <= 4096
                && !path.contains('\\')
                && !path.chars().any(char::is_control)
                && path[1..]
                    .split('/')
                    .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
        })
        .ok_or(EngineError::InvalidResponse)
}

fn executable_section(row: &Value) -> Result<bool, EngineError> {
    match (row["kind"].as_str(), row["section_type"].as_str()) {
        (
            Some("native_executable_section_candidate"),
            Some("PE32 Image Section" | "TE Image Section"),
        ) => Ok(true),
        (
            Some("dispatch_expression"),
            Some("PEI Dependency Section" | "DXE Dependency Section" | "SMM Dependency Section"),
        ) => Ok(false),
        _ => Err(EngineError::InvalidResponse),
    }
}

fn checked_section_size(row: &Value) -> Result<u64, EngineError> {
    row["size_bytes"]
        .as_u64()
        .filter(|value| *value > 0 && *value <= 128 * 1024 * 1024)
        .ok_or(EngineError::InvalidResponse)
}

impl InventoryPlan {
    fn accept(&mut self, row: &Value) -> Result<(), EngineError> {
        let path = section_path(row)?;
        let digest = row["sha256"]
            .as_str()
            .filter(|value| valid_sha(value))
            .ok_or(EngineError::InvalidResponse)?;
        let size = checked_section_size(row)?;
        if !self.paths.insert(path.to_owned()) {
            return Err(EngineError::InvalidResponse);
        }
        self.total_bytes = self
            .total_bytes
            .checked_add(size)
            .filter(|value| *value <= 512 * 1024 * 1024)
            .ok_or(EngineError::InvalidResponse)?;
        if executable_section(row)? {
            self.modules.insert(path.to_owned(), digest.to_owned());
        }
        Ok(())
    }

    fn finish(self, max: usize) -> Result<BTreeMap<String, String>, EngineError> {
        if self.modules.is_empty() || self.modules.len() > max {
            return Err(EngineError::Invalid(
                "Firmware executable inventory is empty or exceeds requested limit",
            ));
        }
        Ok(self.modules)
    }
}

fn inventory_rows<'a>(inventory: &'a Value, digest: &str) -> Result<&'a [Value], EngineError> {
    let rows = inventory["sections"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if inventory["success"] != true
        || inventory["container_sha256"] != digest
        || inventory["filesystem_type"] != "fv"
        || inventory["native_traversal_complete"] != true
        || inventory["corpus_complete"] != false
        || rows.len() > 4096
        || inventory["section_count"].as_u64() != Some(rows.len() as u64)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(rows)
}

fn plan(
    inventory: &Value,
    digest: &str,
    max: usize,
) -> Result<BTreeMap<String, String>, EngineError> {
    let rows = inventory_rows(inventory, digest)?;
    let mut plan = InventoryPlan::default();
    for row in rows {
        plan.accept(row)?;
    }
    plan.finish(max)
}

#[derive(Debug)]
struct ExistingMatch {
    path: String,
    file_id: String,
    language: String,
    native_mapping_verified: bool,
}
#[derive(Default)]
struct ExistingPlan {
    matches: BTreeMap<String, ExistingMatch>,
    paths: BTreeSet<String>,
    file_ids: BTreeSet<String>,
}

fn existing_field<'a>(row: &'a Value, key: &str, max: usize) -> Result<&'a str, EngineError> {
    row[key]
        .as_str()
        .filter(|value| {
            !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
        })
        .ok_or(EngineError::InvalidResponse)
}

impl ExistingMatch {
    fn from_row(row: &Value) -> Result<Self, EngineError> {
        Ok(Self {
            path: existing_field(row, "path", 4096)?.to_owned(),
            file_id: existing_field(row, "domain_file_id", 1024)?.to_owned(),
            language: existing_field(row, "language", 1024)?.to_owned(),
            native_mapping_verified: row["native_mapping_verified"]
                .as_bool()
                .ok_or(EngineError::InvalidResponse)?,
        })
    }
}

fn existing_match(
    row: &Value,
    modules: &BTreeMap<String, String>,
    folder: &str,
) -> Result<(String, ExistingMatch), EngineError> {
    let section = existing_field(row, "section_path", 4096)?;
    let digest = existing_field(row, "section_sha256", 64)?;
    let binding = ExistingMatch::from_row(row)?;
    if modules.get(section).map(String::as_str) != Some(digest)
        || !project_analysis::valid_path(&binding.path)
        || binding.path == "/"
        || (folder != "/" && !binding.path.starts_with(&format!("{folder}/")))
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok((section.to_owned(), binding))
}

impl ExistingPlan {
    fn accept(
        &mut self,
        row: &Value,
        modules: &BTreeMap<String, String>,
        folder: &str,
    ) -> Result<(), EngineError> {
        let (section, binding) = existing_match(row, modules, folder)?;
        if !self.paths.insert(binding.path.clone())
            || !self.file_ids.insert(binding.file_id.clone())
            || self.matches.insert(section, binding).is_some()
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok(())
    }
}

fn existing_rows<'a>(
    response: &'a Value,
    digest: &str,
    count: usize,
) -> Result<&'a [Value], EngineError> {
    let rows = response["matches"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if response["success"] != true
        || response["complete"] != true
        || response["container_sha256"] != digest
        || response["count"].as_u64() != Some(count as u64)
        || rows.len() != count
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(rows)
}

fn existing_plan(
    response: &Value,
    modules: &BTreeMap<String, String>,
    digest: &str,
    folder: &str,
) -> Result<BTreeMap<String, ExistingMatch>, EngineError> {
    let rows = existing_rows(response, digest, modules.len())?;
    let mut plan = ExistingPlan::default();
    for row in rows {
        plan.accept(row, modules, folder)?;
    }
    Ok(plan.matches)
}

async fn post(
    lease: &mut ProjectLease<'_>,
    path: &str,
    args: Value,
    seconds: u64,
) -> Result<Value, EngineError> {
    project_analysis::request(
        lease,
        crate::dispatch::NativeRequest::scoped(
            Method::POST,
            path,
            &[],
            Some(args.as_object().expect("internal arguments").clone()),
            Duration::from_secs(seconds),
        ),
    )
    .await
}

#[derive(Debug)]
pub(crate) struct ModuleIdentity {
    pub(crate) section_sha256: String,
    pub(crate) domain_file_id: String,
    pub(crate) language: String,
    pub(crate) native_mapping_verified: bool,
    pub(crate) mapping_repaired: bool,
}

impl ModuleIdentity {
    pub(crate) async fn verify(
        &self,
        lease: &mut ProjectLease<'_>,
        path: &str,
        name: &str,
    ) -> Result<(), EngineError> {
        let v =
            project_analysis::get(lease, "/get_current_program_info", &[("program", name)]).await?;
        if v["path"] != path
            || v["name"] != name
            || !v["source_sha256"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&self.section_sha256))
            || v["domain_file_id"] != self.domain_file_id
            || v["language"] != self.language
        {
            return Err(EngineError::Rejected("Native program identity differs from verified firmware import; open program preserved".into()));
        }
        Ok(())
    }
}

pub(crate) struct ImportInput<'a> {
    pub(crate) transfers: &'a Transfers,
    pub(crate) spec: &'a project_analysis::ProjectAnalysisJob,
    pub(crate) cancel: &'a watch::Receiver<bool>,
}

struct StagedSource {
    file: tokio::fs::File,
    begun: Value,
    stage: String,
    size: u64,
    digest: String,
}

struct FirmwareSource {
    file: tokio::fs::File,
    name: String,
    size: u64,
    digest: String,
}

fn source_selection<'a>(input: &'a ImportInput<'_>) -> Result<(&'a str, &'a str), EngineError> {
    let path = input
        .spec
        .firmware_workspace_path
        .as_deref()
        .ok_or(EngineError::Configuration)?;
    let digest = input
        .spec
        .firmware_sha256
        .as_deref()
        .ok_or(EngineError::Configuration)?;
    Ok((path, digest))
}

fn stage_id(begun: &Value) -> Result<String, EngineError> {
    begun["stage_id"]
        .as_str()
        .filter(|value| Uuid::parse_str(value).is_ok())
        .map(str::to_owned)
        .ok_or(EngineError::InvalidResponse)
}

async fn read_source(input: &ImportInput<'_>) -> Result<FirmwareSource, EngineError> {
    let (path, expected) = source_selection(input)?;
    let (file, name, size, digest) = input
        .transfers
        .input_limited(path, 256 * 1024 * 1024)
        .await?;
    if digest != expected || size == 0 {
        return Err(EngineError::Invalid("Firmware source identity mismatch"));
    }
    Ok(FirmwareSource {
        file,
        name,
        size,
        digest,
    })
}

async fn begin_stage(
    lease: &mut ProjectLease<'_>,
    source: FirmwareSource,
) -> Result<StagedSource, EngineError> {
    let begun = post(
        lease,
        "/artifact_stage_begin",
        json!({"name":source.name,"size_bytes":source.size,"sha256":source.digest}),
        60,
    )
    .await?;
    let stage = stage_id(&begun)?;
    Ok(StagedSource {
        file: source.file,
        begun,
        stage,
        size: source.size,
        digest: source.digest,
    })
}

async fn stage_source(
    lease: &mut ProjectLease<'_>,
    input: &ImportInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<StagedSource>, EngineError> {
    let (_, digest) = source_selection(input)?;
    progress.stage = "firmware_staging".into();
    checkpoint(
        progress,
        json!({"event":"firmware_import_started","container_sha256":digest}),
    )?;
    let source = read_source(input).await?;
    if *input.cancel.borrow() {
        return Ok(None);
    }
    begin_stage(lease, source).await.map(Some)
}

async fn finish_stage(
    lease: &mut ProjectLease<'_>,
    stage: &str,
    progress: &Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let cleanup = cleanup_stage(lease, stage).await;
    if !lease.confirmed() {
        return Err(EngineError::OutcomeUnknown);
    }
    checkpoint(
        progress,
        json!({"event":"firmware_stage_cleanup",
        "stage_id":stage,"confirmed":cleanup.is_empty()}),
    )?;
    if !cleanup.is_empty() {
        return Err(EngineError::TransferIncomplete(format!(
            "{cleanup}; stage_id={stage}"
        )));
    }
    Ok(())
}

struct UploadedSource {
    path: String,
    digest: String,
}

struct FirmwarePlan {
    uploaded: UploadedSource,
    inventory: Value,
    modules: BTreeMap<String, String>,
    existing: Option<BTreeMap<String, ExistingMatch>>,
}

impl FirmwarePlan {
    fn path_for(&self, section: &str) -> String {
        self.existing
            .as_ref()
            .and_then(|rows| rows.get(section))
            .map(|record| record.path.clone())
            .unwrap_or_else(|| program_path(&self.uploaded.digest, section))
    }

    fn planned(&self) -> Vec<Value> {
        self.modules
            .iter()
            .map(|(section, digest)| {
                json!({
                    "path":self.path_for(section),"section_sha256":digest
                })
            })
            .collect()
    }

    fn checkpoint(
        &self,
        progress: &mut Progress,
        checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        let hash = serde_json::to_vec(&self.inventory).map_err(|_| EngineError::InvalidResponse)?;
        progress.firmware_total = self.modules.len();
        progress.stage = "firmware_import".into();
        checkpoint(
            progress,
            json!({"event":"firmware_inventory",
            "container_sha256":self.uploaded.digest,
            "inventory_sha256":format!("{:x}", Sha256::digest(hash)),
            "executable_sections":self.modules.len(),
            "section_count":self.inventory["section_count"],
            "ffs_records_seen":self.inventory["ffs_records_seen"],
            "other_sections":self.inventory["other_sections"],
            "container_filesystem_type":self.inventory["container_filesystem_type"],
            "planned":self.planned(),"corpus_complete":false}),
        )
    }
}

async fn existing_records(
    lease: &mut ProjectLease<'_>,
    plan: &FirmwarePlan,
    folder: &str,
) -> Result<BTreeMap<String, ExistingMatch>, EngineError> {
    let response = post(
        lease,
        "/match_firmware_existing",
        json!({"file_path":plan.uploaded.path,
            "sha256":plan.uploaded.digest,"folder":folder}),
        180,
    )
    .await?;
    let records = existing_plan(&response, &plan.modules, &plan.uploaded.digest, folder)?;
    if !project_analysis::no_open_programs(lease).await? {
        return Err(EngineError::InvalidResponse);
    }
    Ok(records)
}

async fn match_existing(
    lease: &mut ProjectLease<'_>,
    plan: &FirmwarePlan,
    input: &ImportInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<BTreeMap<String, ExistingMatch>>, EngineError> {
    let Some(folder) = &input.spec.firmware_existing_folder else {
        return Ok(None);
    };
    let records = existing_records(lease, plan, folder).await?;
    checkpoint(
        progress,
        json!({"event":"firmware_existing_preflight","folder":folder,
        "matched_programs":records.len(),"container_sha256":plan.uploaded.digest}),
    )?;
    Ok(Some(records))
}

async fn prepare_firmware(
    lease: &mut ProjectLease<'_>,
    uploaded: UploadedSource,
    input: &ImportInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<FirmwarePlan, EngineError> {
    let inventory = post(
        lease,
        "/inventory_firmware_container",
        json!({"file_path":uploaded.path,"sha256":uploaded.digest}),
        180,
    )
    .await?;
    let modules = plan(&inventory, &uploaded.digest, input.spec.max_programs)?;
    let mut prepared = FirmwarePlan {
        uploaded,
        inventory,
        modules,
        existing: None,
    };
    prepared.existing = match_existing(lease, &prepared, input, progress, checkpoint).await?;
    prepared.checkpoint(progress, checkpoint)?;
    Ok(prepared)
}

struct SectionInput<'a> {
    plan: &'a FirmwarePlan,
    spec: &'a project_analysis::ProjectAnalysisJob,
    section: &'a str,
    sha: &'a str,
    path: String,
}

struct SectionVerified {
    mapped: bool,
    repaired: bool,
}

impl SectionInput<'_> {
    fn binding(&self) -> Option<&ExistingMatch> {
        self.plan
            .existing
            .as_ref()
            .and_then(|records| records.get(self.section))
    }

    fn import_args(&self) -> Value {
        let uploaded = &self.plan.uploaded;
        json!({"file_path":uploaded.path,"sha256":uploaded.digest,
            "section_path":self.section,"section_sha256":self.sha})
    }

    fn binding_args(&self, binding: &ExistingMatch) -> Value {
        let mut args = self.import_args();
        args["program_path"] = json!(self.path);
        args["domain_file_id"] = json!(binding.file_id);
        if self.spec.repair_compact_pe_mappings {
            args["repair_compact_pe_mappings"] = json!(true);
        }
        args
    }
}

async fn call_section(
    lease: &mut ProjectLease<'_>,
    section: &SectionInput<'_>,
) -> Result<Value, EngineError> {
    let (endpoint, args) = match section.binding() {
        Some(binding) => (
            "/bind_firmware_existing_section",
            section.binding_args(binding),
        ),
        None => ("/import_firmware_section", section.import_args()),
    };
    post(lease, endpoint, args, 180).await
}

fn section_response_valid(section: &SectionInput<'_>, response: &Value) -> bool {
    response["success"] == true
        && response["verified"] == true
        && response["corpus_complete"] == false
        && response["source_sha256"] == section.sha
        && response["path"] == section.path
        && response["reused"].as_bool().is_some()
        && ["domain_file_id", "language"].iter().all(|key| {
            response[*key]
                .as_str()
                .is_some_and(|value| !value.is_empty() && value.len() <= 1024)
        })
}

fn binding_verification(
    section: &SectionInput<'_>,
    response: &Value,
) -> Result<SectionVerified, EngineError> {
    let Some(binding) = section.binding() else {
        return Ok(SectionVerified {
            mapped: true,
            repaired: false,
        });
    };
    let mapped = response["native_mapping_verified"]
        .as_bool()
        .ok_or(EngineError::InvalidResponse)?;
    let repaired = match response.get("mapping_repaired") {
        Some(value) => value.as_bool().ok_or(EngineError::InvalidResponse)?,
        None if !section.spec.repair_compact_pe_mappings => false,
        None => return Err(EngineError::InvalidResponse),
    };
    let verified = SectionVerified { mapped, repaired };
    verify_binding_state(section, binding, response, &verified)?;
    Ok(verified)
}

fn mapping_evidence_valid(
    section: &SectionInput<'_>,
    binding: &ExistingMatch,
    response: &Value,
    flags: &SectionVerified,
) -> bool {
    let repair_requested = section.spec.repair_compact_pe_mappings;
    if flags.repaired && (!repair_requested || binding.native_mapping_verified || !flags.mapped) {
        return false;
    }
    if !flags.repaired && flags.mapped != binding.native_mapping_verified {
        return false;
    }
    !(repair_requested
        && !flags.mapped
        && response["mapping_repair_reason"]
            .as_str()
            .is_none_or(|value| value.is_empty() || value.len() > 1024))
}

fn binding_identity_valid(binding: &ExistingMatch, response: &Value) -> bool {
    response["existing_binding"] == true
        && response["reused"] == true
        && response["domain_file_id"] == binding.file_id
        && response["language"] == binding.language
        && response["provenance_changed"].as_bool().is_some()
}

fn verify_binding_state(
    section: &SectionInput<'_>,
    binding: &ExistingMatch,
    response: &Value,
    flags: &SectionVerified,
) -> Result<(), EngineError> {
    if !mapping_evidence_valid(section, binding, response, flags)
        || !binding_identity_valid(binding, response)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

fn section_verified_event(
    section: &SectionInput<'_>,
    response: &Value,
    flags: &SectionVerified,
) -> Value {
    json!({"event":"firmware_section_verified",
        "path":section.path,"section_sha256":section.sha,
        "domain_file_id":response["domain_file_id"],"language":response["language"],
        "reused":response["reused"],"native_inventory_reused":response["native_inventory_reused"],
        "existing_binding":section.binding().is_some(),
        "provenance_changed":response["provenance_changed"],
        "native_mapping_verified":flags.mapped,"mapping_repaired":flags.repaired,
        "mapping_repair_reason":response["mapping_repair_reason"]})
}

fn tally_section(
    section: &SectionInput<'_>,
    response: &Value,
    verified: &SectionVerified,
    progress: &mut Progress,
) {
    if section.binding().is_some() {
        progress.firmware_bound_existing += 1;
        if response["provenance_changed"] == true {
            progress.firmware_provenance_changed += 1;
        }
        if verified.repaired {
            progress.firmware_mapping_repaired += 1;
        }
    }
    progress.firmware_imported += 1;
    if response["reused"] == true {
        progress.firmware_reused += 1;
    }
}

fn section_identity(
    section: &SectionInput<'_>,
    response: &Value,
    verified: SectionVerified,
) -> ModuleIdentity {
    ModuleIdentity {
        section_sha256: section.sha.to_owned(),
        domain_file_id: response["domain_file_id"]
            .as_str()
            .expect("verified string")
            .to_owned(),
        language: response["language"]
            .as_str()
            .expect("verified string")
            .to_owned(),
        native_mapping_verified: verified.mapped,
        mapping_repaired: verified.repaired,
    }
}

fn record_section(
    section: &SectionInput<'_>,
    response: &Value,
    verified: SectionVerified,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<ModuleIdentity, EngineError> {
    tally_section(section, response, &verified, progress);
    checkpoint(
        progress,
        section_verified_event(section, response, &verified),
    )?;
    Ok(section_identity(section, response, verified))
}

async fn rejected_section(
    lease: &mut ProjectLease<'_>,
    section: &SectionInput<'_>,
    reason: &str,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    if !project_analysis::no_open_programs(lease).await? {
        return Err(EngineError::Rejected(
            "Native import rejection left open program handles".into(),
        ));
    }
    progress.firmware_failed += 1;
    checkpoint(
        progress,
        json!({"event":"firmware_section_failed",
        "path":section.path,"section_sha256":section.sha,
        "reason":reason.chars().take(512).collect::<String>()}),
    )
}

async fn confirmed_section(
    lease: &mut ProjectLease<'_>,
    section: &SectionInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<Value>, EngineError> {
    let response = match call_section(lease, section).await {
        Ok(response) => response,
        Err(EngineError::Rejected(reason) | EngineError::CallerRejected(reason))
            if lease.confirmed() =>
        {
            rejected_section(lease, section, &reason, progress, checkpoint).await?;
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !section_response_valid(section, &response)
        || !project_analysis::no_open_programs(lease).await?
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(Some(response))
}

async fn import_section(
    lease: &mut ProjectLease<'_>,
    section: SectionInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<ModuleIdentity>, EngineError> {
    checkpoint(
        progress,
        json!({"event":"firmware_section_started",
        "path":section.path,"section_sha256":section.sha,
        "existing_binding":section.binding().is_some()}),
    )?;
    let Some(response) = confirmed_section(lease, &section, progress, checkpoint).await? else {
        return Ok(None);
    };
    let verified = binding_verification(&section, &response)?;
    record_section(&section, &response, verified, progress, checkpoint).map(Some)
}

async fn import_sections(
    lease: &mut ProjectLease<'_>,
    plan: &FirmwarePlan,
    input: &ImportInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<BTreeMap<String, ModuleIdentity>, EngineError> {
    let mut imported = BTreeMap::new();
    for (section, digest) in &plan.modules {
        if *input.cancel.borrow() {
            break;
        }
        let entry = SectionInput {
            plan,
            spec: input.spec,
            section,
            sha: digest,
            path: plan.path_for(section),
        };
        let path = entry.path.clone();
        if let Some(identity) = import_section(lease, entry, progress, checkpoint).await? {
            imported.insert(path, identity);
        }
    }
    Ok(imported)
}

async fn upload_source(
    lease: &mut ProjectLease<'_>,
    staged: &mut StagedSource,
) -> Result<UploadedSource, EngineError> {
    let path = upload_stage(
        lease,
        &staged.begun,
        &staged.stage,
        StageUpload {
            file: &mut staged.file,
            size: staged.size,
            digest: &staged.digest,
        },
    )
    .await?;
    Ok(UploadedSource {
        path,
        digest: staged.digest.clone(),
    })
}

async fn staged_import(
    lease: &mut ProjectLease<'_>,
    staged: &mut StagedSource,
    input: &ImportInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<BTreeMap<String, ModuleIdentity>, EngineError> {
    checkpoint(
        progress,
        json!({"event":"firmware_stage_created",
        "stage_id":staged.stage,"container_sha256":staged.digest}),
    )?;
    let uploaded = upload_source(lease, staged).await?;
    if *input.cancel.borrow() {
        return Ok(BTreeMap::new());
    }
    let plan = prepare_firmware(lease, uploaded, input, progress, checkpoint).await?;
    import_sections(lease, &plan, input, progress, checkpoint).await
}

pub(crate) async fn import(
    lease: &mut ProjectLease<'_>,
    input: ImportInput<'_>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<BTreeMap<String, ModuleIdentity>, EngineError> {
    let Some(mut source) = stage_source(lease, &input, progress, checkpoint).await? else {
        return Ok(BTreeMap::new());
    };
    let result = staged_import(lease, &mut source, &input, progress, checkpoint).await;
    finish_stage(lease, &source.stage, progress, checkpoint).await?;
    result
}
