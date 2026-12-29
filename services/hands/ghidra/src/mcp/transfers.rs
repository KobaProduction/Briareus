use super::*;

fn decode_transfer<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, EngineError> {
    serde_json::from_value(args).map_err(|_| EngineError::Invalid("invalid transfer arguments"))
}

struct WorkerCommand {
    action: &'static str,
    heap: Option<u32>,
    timeout: std::time::Duration,
}

fn worker_timeout(args: &Arguments) -> Result<f64, EngineError> {
    match args.get("timeout_seconds") {
        Some(value) => value
            .as_f64()
            .filter(|seconds| seconds.is_finite() && (1.0..=60.0).contains(seconds))
            .ok_or(EngineError::Invalid("timeout_seconds")),
        None => Ok(30.0),
    }
}

fn worker_heap_size(args: &Arguments) -> Result<u32, EngineError> {
    args.get("max_heap_mb")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or(EngineError::Invalid("max_heap_mb"))
}

fn worker_action(kind: LocalTool) -> &'static str {
    match kind {
        LocalTool::RecoverWorker => "recover",
        LocalTool::StopWorker => "stop",
        _ => "start",
    }
}

type WorkerSelection = (&'static str, Option<u32>, f64);

fn worker_selection(kind: LocalTool, args: &Arguments) -> Result<WorkerSelection, EngineError> {
    if kind == LocalTool::SetHeap {
        local_args(args, &["worker_index", "max_heap_mb"])?;
        Ok(("heap", Some(worker_heap_size(args)?), 30.0))
    } else {
        local_args(args, &["worker_index", "timeout_seconds"])?;
        Ok((worker_action(kind), None, worker_timeout(args)?))
    }
}

fn worker_command(kind: LocalTool, args: &Arguments) -> Result<WorkerCommand, EngineError> {
    let (action, heap, seconds) = worker_selection(kind, args)?;
    Ok(WorkerCommand {
        action,
        heap,
        timeout: std::time::Duration::from_secs_f64(seconds),
    })
}

pub(super) fn cleared_worker_queue(mut worker: Value, count: usize) -> Value {
    worker["cancelled_total"] = serde_json::json!(count);
    worker["cancelled_queued"] = serde_json::json!(count);
    worker["cancelled_running"] = serde_json::json!(0);
    worker
}

impl Ghidra {
    async fn firmware_transfer(
        &self,
        transfers: &Transfers,
        kind: LocalTool,
        args: Value,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::InventoryWorkspaceFirmware => {
                transfers
                    .inventory_firmware(&self.projects, decode_transfer::<InventoryFirmware>(args)?)
                    .await
            }
            _ => {
                transfers
                    .import_firmware_section(
                        &self.projects,
                        decode_transfer::<ImportFirmwareSection>(args)?,
                    )
                    .await
            }
        }
    }

    async fn source_transfer(
        &self,
        transfers: &Transfers,
        kind: LocalTool,
        args: Value,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ImportWorkspaceFile => {
                transfers
                    .import_file(&self.projects, decode_transfer::<ImportFile>(args)?)
                    .await
            }
            LocalTool::ImportWorkspaceProgram => {
                transfers
                    .import_program(&self.projects, decode_transfer::<ImportProgram>(args)?)
                    .await
            }
            _ => {
                transfers
                    .restore_project(&self.projects, decode_transfer::<RestoreProject>(args)?)
                    .await
            }
        }
    }

    async fn export_transfer(
        &self,
        transfers: &Transfers,
        kind: LocalTool,
        args: Value,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ExportProgramToWorkspace => {
                transfers
                    .export_program(&self.projects, decode_transfer::<ExportProgram>(args)?)
                    .await
            }
            _ => {
                transfers
                    .archive_project(&self.projects, decode_transfer::<ArchiveProject>(args)?)
                    .await
            }
        }
    }

    pub(super) async fn transfer_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        let transfers = self
            .transfers
            .as_ref()
            .ok_or(EngineError::Invalid("workspace transfer is not configured"))?;
        let args = Value::Object(args);
        match kind {
            LocalTool::InventoryWorkspaceFirmware | LocalTool::ImportWorkspaceFirmwareSection => {
                self.firmware_transfer(transfers, kind, args).await
            }
            LocalTool::ImportWorkspaceFile
            | LocalTool::ImportWorkspaceProgram
            | LocalTool::RestoreWorkspaceProject => {
                self.source_transfer(transfers, kind, args).await
            }
            _ => self.export_transfer(transfers, kind, args).await,
        }
    }

    async fn perform_worker_command(
        &self,
        supervisor: &crate::supervisor::Supervisor,
        index: usize,
        command: WorkerCommand,
    ) -> Result<Value, EngineError> {
        let value = self
            .projects
            .control_worker(
                crate::projects::WorkerControl {
                    supervisor,
                    index,
                    action: command.action,
                    heap: command.heap,
                    timeout: command.timeout,
                },
                self.jobs.as_ref(),
            )
            .await?;
        if let Some(jobs) = &self.jobs {
            jobs.reconcile_worker(index)?;
        }
        Ok(value)
    }

    pub(super) async fn worker_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        let supervisor = self
            .supervisor
            .as_ref()
            .ok_or(EngineError::Invalid("native supervisor not configured"))?;
        let index = worker_index(&args)?;
        if kind == LocalTool::HeapSettings {
            local_args(&args, &["worker_index"])?;
            return self.projects.worker_heap_settings(supervisor, index).await;
        }
        let command = worker_command(kind, &args)?;
        self.perform_worker_command(supervisor, index, command)
            .await
    }
}
