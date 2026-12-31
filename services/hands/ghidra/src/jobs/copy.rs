use super::*;

fn safe_transfer_path(path: &str, folder: bool) -> bool {
    if !path.starts_with('/') || path.len() > 4096 {
        return false;
    }
    if path == "/" {
        return folder;
    }
    path[1..].split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment.len() <= 255
            && !segment.contains('\\')
            && !segment.chars().any(char::is_control)
    })
}

fn safe_transfer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

pub(super) fn validate_copy_spec(spec: &CrossProjectCopyJob) -> Result<Uuid, EngineError> {
    let id = job_id(&spec.job_id)?;
    if spec.source_project_id.is_empty()
        || spec.destination_project_id.is_empty()
        || spec.source_project_id == spec.destination_project_id
        || !safe_transfer_path(&spec.source_program_path, false)
        || !safe_transfer_path(&spec.target_folder, true)
        || !safe_transfer_name(&spec.target_name)
    {
        return Err(EngineError::Invalid("Invalid cross-project copy selectors"));
    }
    Ok(id)
}

struct ExportedCopy {
    workspace: String,
    payload: Value,
}

struct CopyReceipts<'a> {
    exported: &'a Value,
    imported: &'a Value,
}

fn copy_admission(spec: &CrossProjectCopyJob) -> Value {
    json!({
        "source":spec.source_project_id,"destination":spec.destination_project_id,
        "source_path":spec.source_program_path,"target_folder":spec.target_folder,
        "target_name":spec.target_name
    })
}

fn copy_transfers(work: &Work) -> Result<&crate::transfer::Transfers, EngineError> {
    work.transfers
        .as_ref()
        .ok_or(EngineError::Invalid("workspace transfer unavailable"))
}

fn copy_export_request(
    spec: &CrossProjectCopyJob,
    workspace: &str,
) -> crate::transfer::ExportProgram {
    crate::transfer::ExportProgram {
        project_id: spec.source_project_id.clone(),
        program_name: spec.source_program_path.clone(),
        workspace_path: workspace.into(),
        overwrite: false,
    }
}

fn copy_import_request(
    spec: &CrossProjectCopyJob,
    workspace: &str,
) -> crate::transfer::ImportProgram {
    crate::transfer::ImportProgram {
        project_id: spec.destination_project_id.clone(),
        workspace_path: workspace.into(),
        target_folder: spec.target_folder.clone(),
        target_name: spec.target_name.clone(),
        overwrite: false,
    }
}

fn copy_native_request() -> NativeRequest {
    NativeRequest {
        method: Method::GET,
        path: "/cross_project_copy".into(),
        query: BTreeMap::new(),
        body: None,
        timeout: Duration::from_secs(1800),
    }
}

fn copy_work(
    spec: CrossProjectCopyJob,
    transfers: crate::transfer::Transfers,
) -> Result<Work, EngineError> {
    let id = validate_copy_spec(&spec)?;
    let source = spec.source_project_id.clone();
    let program = spec.source_program_path.clone();
    Ok(Work {
        id,
        project: source,
        program,
        request: copy_native_request(),
        script: false,
        source: None,
        project_analysis: None,
        expected_generation: None,
        dependency_selection: None,
        transfers: Some(transfers),
        resume: None,
        cross_copy: Some(spec),
    })
}

fn domain_parent(path: &str) -> &str {
    path.rsplit_once('/').map_or(
        "/",
        |(parent, _)| if parent.is_empty() { "/" } else { parent },
    )
}

fn domain_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn destination_path(folder: &str, name: &str) -> String {
    if folder == "/" {
        format!("/{name}")
    } else {
        format!("{folder}/{name}")
    }
}

async fn exact_project_listing(
    pool: &ProjectPool,
    id: &str,
    folder: &str,
) -> Result<Value, EngineError> {
    let query = BTreeMap::from([("folder".into(), folder.to_owned())]);
    pool.call(
        id,
        crate::engine::NativeCall::get("/list_project_files", &query, Duration::from_secs(60)),
    )
    .await
}

fn matching_project_files<'a>(list: &'a Value, path: &str) -> Result<Vec<&'a Value>, EngineError> {
    let files = list["files"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    let name = domain_name(path);
    Ok(files
        .iter()
        .filter(|file| file["name"] == name && file["path"] == path)
        .collect())
}

pub(super) fn confirmed_copy_digest<'a>(
    export: &'a Value,
    workspace: &str,
) -> Result<&'a str, EngineError> {
    let digest = export["sha256"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?;
    if export["path"] != workspace
        || digest.len() != 64
        || !digest.bytes().all(|v| v.is_ascii_hexdigit())
        || export["size_bytes"].as_u64().is_none_or(|v| v == 0)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(digest)
}

pub(super) fn verified_copy_import(
    copy: &CrossProjectCopyJob,
    output: &Value,
    digest: &str,
) -> Result<(), EngineError> {
    if output["sha256"] != digest
        || output["result"]["success"] != true
        || output["result"]["program"] != copy.target_name
        || output["result"]["folder"] != copy.target_folder
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

pub(super) fn copy_proof(
    spec: &CrossProjectCopyJob,
    export: &Value,
    imported: &Value,
    path: &str,
) -> Value {
    json!({
        "success":true,"copy_stage_complete":true,
        "source_project_id":spec.source_project_id,
        "destination_project_id":spec.destination_project_id,
        "source_program_path":spec.source_program_path,"destination_path":path,
        "transfer_sha256":export["sha256"],"import_sha256":imported["sha256"],
        "destination_readback_verified":true,"source_still_present":true,
        "content_identity_verified":false,"source_deletion_performed":false,
        "move_complete":false,
        "source_deletion_requires_separate_authorization":spec.mode==TransferMode::Move,
        "note":"GZF transport, destination listing and matching content type verified; full native program content equivalence not proven"
    })
}
impl Jobs {
    pub async fn start_cross_project_copy(
        &self,
        pool: &ProjectPool,
        spec: CrossProjectCopyJob,
        transfers: crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        let work = copy_work(spec, transfers)?;
        self.start(pool, work).await
    }

    fn transfer_stage(&self, id: Uuid, stage: &str, evidence: Value) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal.records.get(&id).cloned().ok_or_else(storage)?;
        let mut progress = record.transfer_progress.take().unwrap_or_else(|| json!({}));
        if !progress.is_object() {
            return Err(storage());
        }
        progress[stage] = evidence;
        record.transfer_progress = Some(progress);
        if stage != "admitted" {
            if record.state == State::Accepted && record.cancel_requested {
                return Err(EngineError::Queue("cancelled"));
            }
            record.started_at_ms.get_or_insert_with(now);
            record.state = State::Running;
        }
        record.updated_at_ms = now();
        journal.put(record)
    }

    fn snapshot_held_worker(
        &self,
        work_id: Uuid,
        lease: &ProjectLease<'_>,
        project: &str,
        stage: &str,
    ) -> Result<(), EngineError> {
        let supervisor = self.supervisor.as_ref().ok_or(EngineError::Invalid(
            "Verified native worker supervisor required for durable cross-project copy",
        ))?;
        let index = lease.worker_index();
        let pid = supervisor.pid(index)?.ok_or(EngineError::Invalid(
            "Cannot identify native worker process before cross-project transfer",
        ))?;
        self.transfer_stage(
            work_id,
            stage,
            json!({
                "project_id":project,"worker_index":index,"worker_pid":pid,
                "repository_identity":lease.repository_identity()
            }),
        )
    }

    pub(super) async fn run_cross_copy(
        &self,
        pool: &ProjectPool,
        work: &Work,
        spec: &CrossProjectCopyJob,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Value, EngineError> {
        self.transfer_stage(work.id, "admitted", copy_admission(spec))?;
        self.cross_copy_preflight(pool, spec).await?;
        if *cancel.borrow() {
            return Err(EngineError::Invalid("Copy cancelled before export"));
        }
        let exported = self.cross_copy_export(pool, work, spec).await?;
        if *cancel.borrow() {
            return Err(EngineError::Invalid("Copy cancelled before import"));
        }
        let imported = self.cross_copy_import(pool, work, spec, &exported).await?;
        let receipts = CopyReceipts {
            exported: &exported.payload,
            imported: &imported,
        };
        self.cross_copy_readback(pool, work, spec, receipts).await
    }

    async fn cross_copy_preflight(
        &self,
        pool: &ProjectPool,
        spec: &CrossProjectCopyJob,
    ) -> Result<(), EngineError> {
        let folder = domain_parent(&spec.source_program_path);
        let source = exact_project_listing(pool, &spec.source_project_id, folder).await?;
        let source_files = matching_project_files(&source, &spec.source_program_path)?;
        if source_files.len() != 1 {
            return Err(EngineError::Invalid(
                "Exact source program path unavailable",
            ));
        }
        let source_type = source_files[0]["content_type"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?;
        if !source_type.to_ascii_lowercase().contains("program") {
            return Err(EngineError::Invalid(
                "Source is not a native Ghidra program",
            ));
        }
        self.cross_copy_empty_target(pool, spec).await?;
        Ok(())
    }

    async fn cross_copy_empty_target(
        &self,
        pool: &ProjectPool,
        spec: &CrossProjectCopyJob,
    ) -> Result<(), EngineError> {
        let listing =
            exact_project_listing(pool, &spec.destination_project_id, &spec.target_folder).await?;
        let path = destination_path(&spec.target_folder, &spec.target_name);
        if !matching_project_files(&listing, &path)?.is_empty() {
            return Err(EngineError::CallerRejected(
                "Destination already exists; cross-project copy never overwrites".into(),
            ));
        }
        Ok(())
    }

    async fn cross_copy_export(
        &self,
        pool: &ProjectPool,
        work: &Work,
        spec: &CrossProjectCopyJob,
    ) -> Result<ExportedCopy, EngineError> {
        let workspace = format!("cross-project-transfers/{}.gzf", work.id);
        let transfers = copy_transfers(work)?;
        let mut lease = pool.lease(&spec.source_project_id).await?;
        self.snapshot_held_worker(work.id, &lease, &spec.source_project_id, "worker_source")?;
        let request = copy_export_request(spec, &workspace);
        let export = transfers.export_program_leased(&mut lease, request).await?;
        confirmed_copy_digest(&export, &workspace)?;
        self.transfer_stage(work.id, "export", export.clone())?;
        Ok(ExportedCopy {
            workspace,
            payload: export,
        })
    }

    async fn cross_copy_import(
        &self,
        pool: &ProjectPool,
        work: &Work,
        spec: &CrossProjectCopyJob,
        exported: &ExportedCopy,
    ) -> Result<Value, EngineError> {
        let transfers = copy_transfers(work)?;
        let digest = confirmed_copy_digest(&exported.payload, &exported.workspace)?;
        let mut lease = pool.lease(&spec.destination_project_id).await?;
        self.snapshot_held_worker(
            work.id,
            &lease,
            &spec.destination_project_id,
            "worker_destination",
        )?;
        let request = copy_import_request(spec, &exported.workspace);
        let response = transfers.import_program_leased(&mut lease, request).await?;
        verified_copy_import(spec, &response, digest).map_err(|_| EngineError::OutcomeUnknown)?;
        self.transfer_stage(work.id, "import", response.clone())?;
        Ok(response)
    }

    async fn cross_copy_readback(
        &self,
        pool: &ProjectPool,
        work: &Work,
        spec: &CrossProjectCopyJob,
        receipts: CopyReceipts<'_>,
    ) -> Result<Value, EngineError> {
        let target_path = destination_path(&spec.target_folder, &spec.target_name);
        let readback = self
            .read_copy_inventory(pool, spec, &target_path)
            .await
            .map_err(|_| EngineError::OutcomeUnknown)?;
        if !readback {
            return Err(EngineError::OutcomeUnknown);
        }
        let proof = copy_proof(spec, receipts.exported, receipts.imported, &target_path);
        self.transfer_stage(work.id, "readback", proof.clone())?;
        Ok(proof)
    }

    async fn read_copy_inventory(
        &self,
        pool: &ProjectPool,
        spec: &CrossProjectCopyJob,
        path: &str,
    ) -> Result<bool, EngineError> {
        let target =
            exact_project_listing(pool, &spec.destination_project_id, &spec.target_folder).await?;
        let destination = matching_project_files(&target, path)?;
        if destination.len() != 1 {
            return Ok(false);
        }
        let folder = domain_parent(&spec.source_program_path);
        let source = exact_project_listing(pool, &spec.source_project_id, folder).await?;
        let original = matching_project_files(&source, &spec.source_program_path)?;
        Ok(original.len() == 1 && original[0]["content_type"] == destination[0]["content_type"])
    }
}
