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
    transfer::{Transfers, cleanup_stage, upload_stage},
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

fn plan(
    inventory: &Value,
    digest: &str,
    max: usize,
) -> Result<BTreeMap<String, String>, EngineError> {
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
    let mut paths = BTreeSet::new();
    let mut total_bytes = 0u64;
    let mut modules = BTreeMap::new();
    for row in rows {
        let path = row["path"]
            .as_str()
            .filter(|s| {
                s.starts_with('/')
                    && s.len() <= 4096
                    && !s.contains('\\')
                    && !s.chars().any(char::is_control)
                    && s[1..]
                        .split('/')
                        .all(|part| !part.is_empty() && !matches!(part, "." | ".."))
            })
            .ok_or(EngineError::InvalidResponse)?;
        let sha = row["sha256"]
            .as_str()
            .filter(|s| valid_sha(s))
            .ok_or(EngineError::InvalidResponse)?;
        if !paths.insert(path)
            || row["size_bytes"]
                .as_u64()
                .is_none_or(|n| n == 0 || n > 128 * 1024 * 1024)
        {
            return Err(EngineError::InvalidResponse);
        }
        total_bytes = total_bytes
            .checked_add(
                row["size_bytes"]
                    .as_u64()
                    .ok_or(EngineError::InvalidResponse)?,
            )
            .filter(|n| *n <= 512 * 1024 * 1024)
            .ok_or(EngineError::InvalidResponse)?;
        match (row["kind"].as_str(), row["section_type"].as_str()) {
            (
                Some("native_executable_section_candidate"),
                Some("PE32 Image Section" | "TE Image Section"),
            ) => {
                modules.insert(path.to_owned(), sha.to_owned());
            }
            (
                Some("dispatch_expression"),
                Some(
                    "PEI Dependency Section" | "DXE Dependency Section" | "SMM Dependency Section",
                ),
            ) => {}
            _ => return Err(EngineError::InvalidResponse),
        }
    }
    if modules.is_empty() || modules.len() > max {
        return Err(EngineError::Invalid(
            "Firmware executable inventory is empty or exceeds requested limit",
        ));
    }
    Ok(modules)
}

#[derive(Debug)]
struct ExistingMatch {
    path: String,
    file_id: String,
    language: String,
    native_mapping_verified: bool,
}
fn existing_plan(
    response: &Value,
    modules: &BTreeMap<String, String>,
    digest: &str,
    folder: &str,
) -> Result<BTreeMap<String, ExistingMatch>, EngineError> {
    let rows = response["matches"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if response["success"] != true
        || response["complete"] != true
        || response["container_sha256"] != digest
        || response["count"].as_u64() != Some(modules.len() as u64)
        || rows.len() != modules.len()
    {
        return Err(EngineError::InvalidResponse);
    }
    let mut result = BTreeMap::new();
    let mut paths = BTreeSet::new();
    let mut file_ids = BTreeSet::new();
    for row in rows {
        let field = |key: &str, max: usize| {
            row[key]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control))
                .ok_or(EngineError::InvalidResponse)
        };
        let section = field("section_path", 4096)?;
        let sha = field("section_sha256", 64)?;
        let path = field("path", 4096)?;
        let id = field("domain_file_id", 1024)?;
        let language = field("language", 1024)?;
        let mapping = row["native_mapping_verified"]
            .as_bool()
            .ok_or(EngineError::InvalidResponse)?;
        if modules.get(section).map(String::as_str) != Some(sha)
            || !crate::project_analysis::valid_path(path)
            || path == "/"
            || (folder != "/" && !path.starts_with(&format!("{folder}/")))
            || !paths.insert(path)
            || !file_ids.insert(id)
            || result
                .insert(
                    section.to_owned(),
                    ExistingMatch {
                        path: path.to_owned(),
                        file_id: id.to_owned(),
                        language: language.to_owned(),
                        native_mapping_verified: mapping,
                    },
                )
                .is_some()
        {
            return Err(EngineError::InvalidResponse);
        }
    }
    Ok(result)
}

async fn post(
    lease: &mut ProjectLease<'_>,
    path: &str,
    args: Value,
    seconds: u64,
) -> Result<Value, EngineError> {
    project_analysis::request(
        lease,
        Method::POST,
        path,
        &[],
        Some(args.as_object().expect("internal arguments").clone()),
        Duration::from_secs(seconds),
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

pub(crate) async fn import(
    lease: &mut ProjectLease<'_>,
    transfers: &Transfers,
    spec: &project_analysis::ProjectAnalysisJob,
    cancel: &watch::Receiver<bool>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<BTreeMap<String, ModuleIdentity>, EngineError> {
    let source = spec
        .firmware_workspace_path
        .as_deref()
        .ok_or(EngineError::Configuration)?;
    let expected = spec
        .firmware_sha256
        .as_deref()
        .ok_or(EngineError::Configuration)?;
    progress.stage = "firmware_staging".into();
    checkpoint(
        progress,
        json!({"event":"firmware_import_started","container_sha256":expected}),
    )?;
    let (mut file, name, size, digest) = transfers.input_limited(source, 256 * 1024 * 1024).await?;
    if digest != expected || size == 0 {
        return Err(EngineError::Invalid("Firmware source identity mismatch"));
    }
    if *cancel.borrow() {
        return Ok(BTreeMap::new());
    }
    let begun = post(
        lease,
        "/artifact_stage_begin",
        json!({"name":name,"size_bytes":size,"sha256":digest}),
        60,
    )
    .await?;
    let stage = begun["stage_id"]
        .as_str()
        .filter(|s| Uuid::parse_str(s).is_ok())
        .ok_or(EngineError::InvalidResponse)?;
    let result = async {
        checkpoint(progress, json!({"event":"firmware_stage_created","stage_id":stage,"container_sha256":digest}))?;
        let native_path = upload_stage(lease, &begun, stage, &mut file, size, &digest).await?;
        if *cancel.borrow() { return Ok(BTreeMap::new()); }
        let inventory = post(lease,"/inventory_firmware_container",json!({"file_path":native_path,"sha256":digest}), 180).await?;
        let modules = plan(&inventory, &digest, spec.max_programs)?;
        let existing = if let Some(folder)=&spec.firmware_existing_folder {
            let response=post(lease,"/match_firmware_existing",json!({"file_path":native_path,"sha256":digest,"folder":folder}),180).await?;
            let plan=existing_plan(&response,&modules,&digest,folder)?;
            if !project_analysis::no_open_programs(lease).await? {return Err(EngineError::InvalidResponse);}
            checkpoint(progress,json!({"event":"firmware_existing_preflight","folder":folder,"matched_programs":plan.len(),"container_sha256":digest}))?;
            Some(plan)
        } else {None};

        let inventory_sha = format!("{:x}",Sha256::digest(serde_json::to_vec(&inventory).map_err(|_| EngineError::InvalidResponse)?));
        progress.firmware_total = modules.len();
        progress.stage = "firmware_import".into();
        let planned: Vec<_> = modules.iter().map(|(section,sha)| json!({
            "path":existing.as_ref().and_then(|p|p.get(section)).map(|m|m.path.clone()).unwrap_or_else(||program_path(&digest,section)),"section_sha256":sha
        })).collect();
        checkpoint(progress,json!({"event":"firmware_inventory","container_sha256":digest,"inventory_sha256":inventory_sha,
            "executable_sections":modules.len(),"section_count":inventory["section_count"],"ffs_records_seen":inventory["ffs_records_seen"],
            "other_sections":inventory["other_sections"],"container_filesystem_type":inventory["container_filesystem_type"],"planned":planned,"corpus_complete":false}))?;
        let mut imported = BTreeMap::new();
        for (section, sha) in modules {
            if *cancel.borrow() { break; }
            let binding=existing.as_ref().and_then(|p|p.get(&section));
            let path=binding.map(|m|m.path.clone()).unwrap_or_else(||program_path(&digest,&section));
            checkpoint(progress,json!({"event":"firmware_section_started","path":path,"section_sha256":sha,"existing_binding":binding.is_some()}))?;
            let result = if let Some(m)=binding {
                let mut args=json!({"file_path":native_path,"sha256":digest,"section_path":section,
                    "section_sha256":sha,"program_path":path,"domain_file_id":m.file_id});
                // Omit the new field for old native backends/default binding.
                if spec.repair_compact_pe_mappings {args["repair_compact_pe_mappings"]=true.into();}
                post(lease,"/bind_firmware_existing_section",args,180).await
            } else {
                post(lease,"/import_firmware_section",json!({"file_path":native_path,"sha256":digest,"section_path":section,"section_sha256":sha}),180).await
            };
            let response = match result {
                Ok(response) => response,
                Err(EngineError::Rejected(reason) | EngineError::CallerRejected(reason)) if lease.confirmed() => {
                    if !project_analysis::no_open_programs(lease).await? {
                        return Err(EngineError::Rejected("Native import rejection left open program handles".into()));
                    }
                    progress.firmware_failed += 1;
                    checkpoint(progress,json!({"event":"firmware_section_failed","path":path,"section_sha256":sha,
                        "reason":reason.chars().take(512).collect::<String>()}))?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if response["success"] != true || response["verified"] != true || response["corpus_complete"] != false
                || response["source_sha256"] != sha || response["path"] != path || response["reused"].as_bool().is_none()
                || ["domain_file_id","language"].iter().any(|k| response[*k].as_str().is_none_or(|v| v.is_empty() || v.len() > 1024))
                || !project_analysis::no_open_programs(lease).await? {
                return Err(EngineError::InvalidResponse);
            }
            let mut mapped=true;
            let mut repaired=false;
            if let Some(m)=binding {
                mapped=response["native_mapping_verified"].as_bool().ok_or(EngineError::InvalidResponse)?;
                repaired=match response.get("mapping_repaired") {
                    Some(v)=>v.as_bool().ok_or(EngineError::InvalidResponse)?,
                    None if !spec.repair_compact_pe_mappings=>false,
                    None=>return Err(EngineError::InvalidResponse),
                };
                if (repaired && (!spec.repair_compact_pe_mappings || m.native_mapping_verified || !mapped))
                    || (!repaired && mapped!=m.native_mapping_verified)
                    || (spec.repair_compact_pe_mappings && !mapped && response["mapping_repair_reason"].as_str().is_none_or(|s|s.is_empty() || s.len()>1024)) {
                    return Err(EngineError::InvalidResponse);
                }
                if response["existing_binding"]!=true || response["reused"]!=true ||
                    response["domain_file_id"]!=m.file_id || response["language"]!=m.language ||
                    response["provenance_changed"].as_bool().is_none() {
                    return Err(EngineError::InvalidResponse);
                }
                progress.firmware_bound_existing+=1;
                if response["provenance_changed"]==true {progress.firmware_provenance_changed+=1;}
                if repaired {progress.firmware_mapping_repaired+=1;}
            }
            progress.firmware_imported += 1;
            if response["reused"] == true { progress.firmware_reused += 1; }
            checkpoint(progress,json!({"event":"firmware_section_verified","path":path,"section_sha256":sha,
                "domain_file_id":response["domain_file_id"],"language":response["language"],"reused":response["reused"],
                "native_inventory_reused":response["native_inventory_reused"],"existing_binding":binding.is_some(),
                "provenance_changed":response["provenance_changed"],"native_mapping_verified":mapped,
                "mapping_repaired":repaired,"mapping_repair_reason":response["mapping_repair_reason"]}))?;
            imported.insert(path, ModuleIdentity {
                section_sha256:sha,
                domain_file_id:response["domain_file_id"].as_str().expect("verified string").to_owned(),
                language:response["language"].as_str().expect("verified string").to_owned(),
                native_mapping_verified:mapped,
                mapping_repaired:repaired,
            });
        }
        Ok(imported)
    }.await;
    let cleanup = cleanup_stage(lease, stage).await;
    if !lease.confirmed() {
        return Err(EngineError::OutcomeUnknown);
    }
    checkpoint(
        progress,
        json!({"event":"firmware_stage_cleanup","stage_id":stage,"confirmed":cleanup.is_empty()}),
    )?;
    if !cleanup.is_empty() {
        return Err(EngineError::TransferIncomplete(format!(
            "{cleanup}; stage_id={stage}"
        )));
    }
    result
}
