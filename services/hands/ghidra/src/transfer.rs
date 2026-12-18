//! Workspace transfers over the native Java staging protocol.
//! One lease covers all requests; uncertain operations never trigger cleanup/replay.
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    engine::{Arguments, EngineError, NativeCall},
    projects::{ProjectLease, ProjectPool},
};

const CHUNK: usize = 1024 * 1024;
const REQUEST: Duration = Duration::from_secs(60);
const LONG: Duration = Duration::from_secs(1800);
const MAX_LIMIT: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Clone)]
pub struct Transfers {
    root: Arc<Dir>,
    mount: PathBuf,
    max_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportFile {
    pub project_id: String,
    pub workspace_path: String,
    #[serde(default = "slash")]
    pub project_folder: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub compiler_spec: String,
    #[serde(default = "yes")]
    pub auto_analyze: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InventoryFirmware {
    pub project_id: String,
    pub workspace_path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportFirmwareSection {
    pub project_id: String,
    pub workspace_path: String,
    pub container_sha256: String,
    pub section_path: String,
    pub section_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportProgram {
    pub project_id: String,
    pub workspace_path: String,
    #[serde(default = "slash")]
    pub target_folder: String,
    #[serde(default)]
    pub target_name: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreProject {
    pub project_id: String,
    pub workspace_path: String,
    pub project_name: String,
    #[serde(default)]
    pub parent_dir: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportProgram {
    pub project_id: String,
    pub workspace_path: String,
    pub program_name: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveProject {
    pub project_id: String,
    pub workspace_path: String,
    #[serde(default)]
    pub overwrite: bool,
}

// Destination and export kind are selected together by the owning MCP route.
struct ExportTarget<'a> {
    workspace_path: &'a str,
    overwrite: bool,
    program: Option<&'a str>,
}

fn slash() -> String {
    "/".into()
}
fn yes() -> bool {
    true
}
fn filesystem(_: std::io::Error) -> EngineError {
    EngineError::Rejected("Workspace file operation failed".into())
}
fn body(value: Value) -> Arguments {
    value.as_object().expect("internal object").clone()
}
fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, EngineError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(EngineError::InvalidResponse)
}
fn number(value: &Value, key: &str) -> Result<u64, EngineError> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or(EngineError::InvalidResponse)
}

// Staging endpoints are structured native operations. A non-object
// response cannot confirm completion of a write or commit.
async fn stage_post(
    lease: &mut ProjectLease<'_>,
    path: &str,
    args: Arguments,
    timeout: Duration,
) -> Result<Value, EngineError> {
    crate::project_analysis::request(
        lease,
        crate::dispatch::NativeRequest::scoped(Method::POST, path, &[], Some(args), timeout),
    )
    .await
}

// The source descriptor and digest always move together across a single
// staged request; callers cannot accidentally swap their bounds.
pub(crate) struct StageUpload<'a> {
    pub file: &'a mut tokio::fs::File,
    pub size: u64,
    pub digest: &'a str,
}

struct StagedSource {
    file: tokio::fs::File,
    name: String,
    size: u64,
    digest: String,
}

impl StagedSource {
    fn new(file: tokio::fs::File, name: String, size: u64, digest: String) -> Self {
        Self {
            file,
            name,
            size,
            digest,
        }
    }
}

fn accepted_stage_chunk(begun: &Value, size: u64) -> Result<usize, EngineError> {
    let chunk = number(begun, "chunk_bytes")?.min(CHUNK as u64) as usize;
    if chunk == 0 || number(begun, "next_offset")? != 0 || number(begun, "expected_size")? != size {
        return Err(EngineError::InvalidResponse);
    }
    Ok(chunk)
}

async fn send_stage_chunk(
    lease: &mut ProjectLease<'_>,
    stage: &str,
    offset: u64,
    data: &[u8],
) -> Result<(), EngineError> {
    let response = stage_post(
        lease,
        "/artifact_stage_write",
        body(json!({
            "stage_id":stage,"offset":offset,"data_base64":STANDARD.encode(data)
        })),
        REQUEST,
    )
    .await?;
    if field(&response, "stage_id")? != stage
        || number(&response, "next_offset")? != offset + data.len() as u64
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

async fn send_stage_bytes(
    lease: &mut ProjectLease<'_>,
    stage: &str,
    file: &mut tokio::fs::File,
    size: u64,
    chunk_size: usize,
) -> Result<(), EngineError> {
    let mut buffer = vec![0; chunk_size];
    let mut offset = 0;
    while offset < size {
        let count = file.read(&mut buffer).await.map_err(filesystem)?;
        if count == 0 || offset + count as u64 > size {
            return Err(EngineError::Invalid("source changed during transfer"));
        }
        send_stage_chunk(lease, stage, offset, &buffer[..count]).await?;
        offset += count as u64;
    }
    if file.read(&mut buffer[..1]).await.map_err(filesystem)? != 0 {
        return Err(EngineError::Invalid("source grew during transfer"));
    }
    Ok(())
}

fn confirmed_stage_finish(
    finished: &Value,
    stage: &str,
    size: u64,
    digest: &str,
) -> Result<String, EngineError> {
    if field(finished, "stage_id")? != stage
        || number(finished, "next_offset")? != size
        || field(finished, "sha256")? != digest
        || finished.get("committed") != Some(&Value::Bool(true))
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(field(finished, "path")?.to_owned())
}

pub(crate) async fn upload_stage(
    lease: &mut ProjectLease<'_>,
    begun: &Value,
    stage: &str,
    upload: StageUpload<'_>,
) -> Result<String, EngineError> {
    let chunk = accepted_stage_chunk(begun, upload.size)?;
    send_stage_bytes(lease, stage, upload.file, upload.size, chunk).await?;
    let finished = stage_post(
        lease,
        "/artifact_stage_finish",
        body(json!({"stage_id":stage})),
        LONG,
    )
    .await?;
    confirmed_stage_finish(&finished, stage, upload.size, upload.digest)
}

fn stage_cancel_confirmed(response: &Value, stage: &str) -> bool {
    response["stage_id"] == stage
        && (response.get("cancelled") == Some(&Value::Bool(true))
            || response.get("already_absent") == Some(&Value::Bool(true)))
}

pub(crate) async fn cleanup_stage(lease: &mut ProjectLease<'_>, stage: &str) -> &'static str {
    if !lease.confirmed() {
        return "Stage retained: native request outcome unknown";
    }
    cancel_confirmed_stage(lease, stage).await
}

async fn cancel_confirmed_stage(lease: &mut ProjectLease<'_>, stage: &str) -> &'static str {
    // A verified archive restore releases its project session. Stage cleanup
    // is worker-scoped and must also work in the confirmed idle state.
    let query = BTreeMap::new();
    let args = body(json!({"stage_id":stage}));
    let result = lease
        .request(NativeCall {
            method: Method::POST,
            path: "/artifact_stage_cancel",
            query: &query,
            body: Some(&args),
            timeout: REQUEST,
        })
        .await;
    match result {
        Ok(response) if stage_cancel_confirmed(&response, stage) => "",
        _ => "Stage cleanup not confirmed",
    }
}

fn input_read_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options
}

async fn hash_source(file: &mut tokio::fs::File, size: u64) -> Result<String, EngineError> {
    let mut hash = Sha256::new();
    let mut read = 0u64;
    let mut bytes = vec![0; CHUNK];
    loop {
        let count = file.read(&mut bytes).await.map_err(filesystem)?;
        if count == 0 {
            break;
        }
        read += count as u64;
        if read > size {
            return Err(EngineError::Invalid("source changed during hashing"));
        }
        hash.update(&bytes[..count]);
    }
    if read != size {
        return Err(EngineError::Invalid("source changed during hashing"));
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn valid_hex_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_firmware_identity(args: &ImportFirmwareSection) -> Result<(), EngineError> {
    if !valid_hex_digest(&args.container_sha256)
        || !valid_hex_digest(&args.section_sha256)
        || args.section_path.is_empty()
        || args.section_path.len() > 4096
    {
        return Err(EngineError::Invalid("exact firmware section identity"));
    }
    Ok(())
}

// A single selected native import operation; its endpoint determines the
// firmware provenance requirements, not a caller-controlled boolean.
struct ImportOperation {
    endpoint: &'static str,
    path_key: &'static str,
    args: Arguments,
}

impl ImportOperation {
    fn firmware(&self) -> bool {
        matches!(
            self.endpoint,
            "/inventory_firmware_container" | "/import_firmware_section"
        )
    }

    fn validate_source(&mut self, size: u64, digest: &str) -> Result<(), EngineError> {
        if !self.firmware() {
            return Ok(());
        }
        if size > 256 * 1024 * 1024 {
            return Err(EngineError::Invalid("firmware input exceeds limit"));
        }
        if self.endpoint == "/import_firmware_section"
            && self.args.get("sha256") != Some(&json!(digest))
        {
            return Err(EngineError::Invalid(
                "firmware source digest differs from inventory",
            ));
        }
        self.args.insert("sha256".into(), json!(digest));
        Ok(())
    }

    async fn dispatch(
        mut self,
        lease: &mut ProjectLease<'_>,
        staged_path: String,
        digest: &str,
    ) -> Result<Value, EngineError> {
        self.args.insert(self.path_key.into(), json!(staged_path));
        if self.endpoint == "/restore_project" {
            return lease.restore(self.args, LONG).await;
        }
        let (section, path) = expected_import_evidence(&self.args, digest);
        let result = lease.post(self.endpoint, self.args, LONG).await?;
        verify_import_response(
            self.endpoint,
            &result,
            digest,
            section.as_ref(),
            path.as_deref(),
        )?;
        Ok(result)
    }
}

fn expected_import_evidence(args: &Arguments, digest: &str) -> (Option<Value>, Option<String>) {
    let section = args.get("section_sha256").cloned();
    let path = args
        .get("section_path")
        .and_then(Value::as_str)
        .map(|value| firmware_section_path(digest, value));
    (section, path)
}

fn verify_import_response(
    endpoint: &str,
    result: &Value,
    digest: &str,
    section: Option<&Value>,
    path: Option<&str>,
) -> Result<(), EngineError> {
    if result.get("success") != Some(&Value::Bool(true)) {
        return Err(EngineError::InvalidResponse);
    }
    match endpoint {
        "/inventory_firmware_container" => verify_firmware_inventory(result, digest),
        "/import_firmware_section" => verify_firmware_section(result, section, path),
        _ => Ok(()),
    }
}

fn firmware_section_path(digest: &str, path: &str) -> String {
    let key = format!("{:x}", Sha256::digest(path.as_bytes()));
    format!(
        "/firmware/{}/{}/{}/module-{}",
        &digest[..32],
        &digest[32..],
        &key[..32],
        &key[32..]
    )
}

fn verify_firmware_inventory(result: &Value, digest: &str) -> Result<(), EngineError> {
    let valid_sections = result["sections"].as_array().is_some_and(|sections| {
        sections.len() <= 4096 && result["section_count"].as_u64() == Some(sections.len() as u64)
    });
    if result["container_sha256"] != digest
        || result["filesystem_type"] != "fv"
        || result["native_traversal_complete"] != true
        || result["corpus_complete"] != false
        || !valid_sections
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

fn verify_firmware_section(
    result: &Value,
    expected_section: Option<&Value>,
    expected_path: Option<&str>,
) -> Result<(), EngineError> {
    let valid_identity = ["domain_file_id", "language"].iter().all(|key| {
        result[*key]
            .as_str()
            .is_some_and(|value| !value.is_empty() && value.len() <= 1024)
    });
    if result.get("source_sha256") != expected_section
        || result["verified"] != true
        || result["corpus_complete"] != false
        || result["reused"].as_bool().is_none()
        || result["path"].as_str() != expected_path
        || !valid_identity
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

async fn begin_stage(
    lease: &mut ProjectLease<'_>,
    name: &str,
    size: u64,
    digest: &str,
) -> Result<(Value, String), EngineError> {
    let begun = stage_post(
        lease,
        "/artifact_stage_begin",
        body(json!({
            "name":name,"size_bytes":size,"sha256":digest
        })),
        REQUEST,
    )
    .await?;
    let stage = field(&begun, "stage_id")?.to_owned();
    if Uuid::parse_str(&stage).is_err() {
        return Err(EngineError::InvalidResponse);
    }
    Ok((begun, stage))
}

async fn perform_staged_import(
    lease: &mut ProjectLease<'_>,
    begun: &Value,
    stage: &str,
    upload: StageUpload<'_>,
    operation: ImportOperation,
) -> Result<Value, EngineError> {
    let digest = upload.digest;
    let path = upload_stage(lease, begun, stage, upload).await?;
    operation.dispatch(lease, path, digest).await
}

fn import_outcome(
    result: Result<Value, EngineError>,
    workspace_path: &str,
    digest: &str,
    stage: &str,
    cleanup: &str,
) -> Result<Value, EngineError> {
    match result {
        Ok(value) => Ok(json!({
            "workspace_path":workspace_path,"sha256":digest,
            "transfer_method":"native_rest_stage","direct_upload_error":"",
            "result":value,"transfer_cleanup_error":cleanup
        })),
        Err(error) if cleanup.is_empty() => Err(error),
        Err(error) => Err(EngineError::TransferIncomplete(format!(
            "{error}; {cleanup}; stage_id={stage}"
        ))),
    }
}

impl Transfers {
    pub fn new(mount: &Path, max_bytes: u64) -> Result<Self, EngineError> {
        if !mount.is_absolute() || max_bytes == 0 || max_bytes > MAX_LIMIT {
            return Err(EngineError::Configuration);
        }
        let mount = mount.canonicalize().map_err(filesystem)?;
        let root = Dir::open_ambient_dir(&mount, ambient_authority()).map_err(filesystem)?;
        Ok(Self {
            root: Arc::new(root),
            mount,
            max_bytes,
        })
    }

    pub fn list_scripts(&self, id: &str, filter: &str) -> Result<Value, EngineError> {
        crate::scripts::list(&self.root, id, filter)
    }

    pub fn install_script(
        &self,
        id: &str,
        name: &str,
        expected: &str,
    ) -> Result<Value, EngineError> {
        crate::scripts::install(&self.root, id, name, expected)
    }

    pub fn read_script(
        &self,
        id: &str,
        name: &str,
    ) -> Result<crate::scripts::ScriptSource, EngineError> {
        crate::scripts::read(&self.root, id, name)
    }

    fn relative(&self, raw: &str) -> Result<PathBuf, EngineError> {
        let normalized = raw.trim().replace('\\', "/");
        let p = Path::new(&normalized);
        let relative = p
            .strip_prefix(&self.mount)
            .unwrap_or_else(|_| Path::new(normalized.trim_start_matches('/')));
        let prefix = self.mount.strip_prefix("/").unwrap_or(&self.mount);
        if (!prefix.as_os_str().is_empty() && relative.starts_with(prefix))
            || relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(EngineError::Invalid("invalid workspace path"));
        }
        Ok(relative.to_path_buf())
    }

    fn open_regular_input(
        &self,
        path: &str,
        limit: u64,
    ) -> Result<(tokio::fs::File, String, u64), EngineError> {
        let relative = self.relative(path)?;
        let name = relative
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or(EngineError::Invalid("filename"))?
            .to_owned();
        let (file, size) = self.source_descriptor(&relative, limit)?;
        Ok((file, name, size))
    }

    fn source_descriptor(
        &self,
        relative: &Path,
        limit: u64,
    ) -> Result<(tokio::fs::File, u64), EngineError> {
        if !self.root.metadata(relative).map_err(filesystem)?.is_file() {
            return Err(EngineError::Invalid(
                "workspace input must be a regular file",
            ));
        }
        let file = self
            .root
            .open_with(relative, &input_read_options())
            .map_err(filesystem)?;
        let metadata = file.metadata().map_err(filesystem)?;
        if !metadata.is_file() || metadata.len() > self.max_bytes.min(limit) {
            return Err(EngineError::Invalid("workspace file type or size"));
        }
        Ok((tokio::fs::File::from_std(file.into_std()), metadata.len()))
    }

    pub(crate) async fn input_limited(
        &self,
        path: &str,
        limit: u64,
    ) -> Result<(tokio::fs::File, String, u64, String), EngineError> {
        let (mut file, name, size) = self.open_regular_input(path, limit)?;
        let digest = hash_source(&mut file, size).await?;
        file.rewind().await.map_err(filesystem)?;
        Ok((file, name, size, digest))
    }

    /// One immutable result per program in a job-scoped workspace directory.
    /// No user-supplied filenames and no replacement of previous evidence.
    fn output_directory(&self, job: Uuid) -> Result<Dir, EngineError> {
        let mut dir = self.root.try_clone().map_err(filesystem)?;
        for component in ["analysis-results", &job.to_string()] {
            match dir.create_dir(component) {
                Ok(()) => crate::jobs::sync_directory(&dir)?,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(filesystem(error)),
            }
            let metadata = dir.symlink_metadata(component).map_err(filesystem)?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(EngineError::Invalid("Invalid project export directory"));
            }
            dir = dir.open_dir(component).map_err(filesystem)?;
        }
        Ok(dir)
    }

    pub(crate) fn project_output(
        &self,
        job: Uuid,
        program_path: &str,
        remaining_bytes: u64,
    ) -> Result<ProjectOutput, EngineError> {
        let dir = self.output_directory(job)?;
        let name = format!("{:x}.ndjson", Sha256::digest(program_path.as_bytes()));
        let path = format!("analysis-results/{job}/{name}");
        let temp = TemporaryOutput::new_named(dir, format!("{name}.partial"), true)?;
        crate::jobs::sync_directory(&temp.dir)?;
        Ok(ProjectOutput {
            temp,
            path,
            name,
            hash: Sha256::new(),
            bytes: 0,
            limit: self.max_bytes.min(256 * 1024 * 1024).min(remaining_bytes),
        })
    }

    /// Open only an immutable job output with the expected program-derived
    /// filename. Keep the same descriptor for validation and row reuse.
    pub(crate) fn open_project_checkpoint(
        &self,
        artifact: &Value,
        program_path: &str,
    ) -> Result<tokio::fs::File, EngineError> {
        let checkpoint = CheckpointPath::verify(artifact, program_path, self.max_bytes)?;
        let dir = self.checkpoint_directory(&checkpoint.directory)?;
        open_checkpoint_file(&dir, &checkpoint, self.max_bytes)
    }

    fn checkpoint_directory(&self, components: &[String; 2]) -> Result<Dir, EngineError> {
        let mut dir = self.root.try_clone().map_err(filesystem)?;
        for component in components {
            let metadata = dir.symlink_metadata(component).map_err(filesystem)?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(EngineError::Invalid(
                    "Invalid project export checkpoint directory",
                ));
            }
            dir = dir.open_dir(component).map_err(filesystem)?;
        }
        Ok(dir)
    }

    pub(crate) async fn verify_project_output(
        &self,
        artifact: &Value,
        program_path: &str,
    ) -> Result<bool, EngineError> {
        let mut file = self.open_project_checkpoint(artifact, program_path)?;
        let size = number(artifact, "size_bytes")?;
        let mut bytes = vec![0; CHUNK];
        let mut hash = Sha256::new();
        let mut read = 0u64;
        loop {
            let n = file.read(&mut bytes).await.map_err(filesystem)?;
            if n == 0 {
                break;
            }
            read += n as u64;
            if read > size {
                return Ok(false);
            }
            hash.update(&bytes[..n]);
        }
        Ok(read == size && field(artifact, "sha256")? == format!("{:x}", hash.finalize()))
    }

    pub async fn import_file(
        &self,
        pool: &ProjectPool,
        args: ImportFile,
    ) -> Result<Value, EngineError> {
        self.import(
            pool,
            &args.project_id,
            &args.workspace_path,
            ImportOperation {
                endpoint: "/import_file",
                path_key: "file_path",
                args: body(json!({"project_folder":args.project_folder,
                "language":args.language,"compiler_spec":args.compiler_spec,
                "auto_analyze":args.auto_analyze})),
            },
        )
        .await
    }

    pub async fn inventory_firmware(
        &self,
        pool: &ProjectPool,
        args: InventoryFirmware,
    ) -> Result<Value, EngineError> {
        self.import(
            pool,
            &args.project_id,
            &args.workspace_path,
            ImportOperation {
                endpoint: "/inventory_firmware_container",
                path_key: "file_path",
                args: Arguments::new(),
            },
        )
        .await
    }

    pub async fn import_firmware_section(
        &self,
        pool: &ProjectPool,
        args: ImportFirmwareSection,
    ) -> Result<Value, EngineError> {
        validate_firmware_identity(&args)?;
        self.import(
            pool,
            &args.project_id,
            &args.workspace_path,
            ImportOperation {
                endpoint: "/import_firmware_section",
                path_key: "file_path",
                args: body(json!({"sha256":args.container_sha256,
                "section_path":args.section_path,"section_sha256":args.section_sha256})),
            },
        )
        .await
    }

    pub async fn import_program(
        &self,
        pool: &ProjectPool,
        args: ImportProgram,
    ) -> Result<Value, EngineError> {
        self.import(
            pool,
            &args.project_id,
            &args.workspace_path,
            ImportOperation {
                endpoint: "/import_program",
                path_key: "gzf_path",
                args: body(json!({"target_folder":args.target_folder,
                "target_name":args.target_name,"overwrite":args.overwrite})),
            },
        )
        .await
    }

    pub async fn restore_project(
        &self,
        pool: &ProjectPool,
        args: RestoreProject,
    ) -> Result<Value, EngineError> {
        if args.project_name.trim().is_empty() {
            return Err(EngineError::Invalid("project_name"));
        }
        let _allocation = pool.lifecycle()?;
        self.import(
            pool,
            &args.project_id,
            &args.workspace_path,
            ImportOperation {
                endpoint: "/restore_project",
                path_key: "gar_path",
                args: body(json!({"project_name":args.project_name,
                "parent_dir":args.parent_dir})),
            },
        )
        .await
    }

    async fn import(
        &self,
        pool: &ProjectPool,
        id: &str,
        workspace_path: &str,
        mut operation: ImportOperation,
    ) -> Result<Value, EngineError> {
        let limit = if operation.firmware() {
            256 * 1024 * 1024
        } else {
            self.max_bytes
        };
        let (file, name, size, digest) = self.input_limited(workspace_path, limit).await?;
        operation.validate_source(size, &digest)?;
        let mut lease = pool.lease(id).await?;
        let source = StagedSource::new(file, name, size, digest);
        self.import_staged(&mut lease, workspace_path, operation, source)
            .await
    }

    pub(crate) async fn import_program_leased(
        &self,
        lease: &mut ProjectLease<'_>,
        args: ImportProgram,
    ) -> Result<Value, EngineError> {
        if lease.project_id()? != args.project_id {
            return Err(EngineError::Invalid("Wrong import project lease"));
        }
        let mut operation = ImportOperation {
            endpoint: "/import_program",
            path_key: "gzf_path",
            args: body(json!({"target_folder":args.target_folder,
                "target_name":args.target_name,"overwrite":args.overwrite})),
        };
        let (file, name, size, digest) = self
            .input_limited(&args.workspace_path, self.max_bytes)
            .await?;
        operation.validate_source(size, &digest)?;
        let source = StagedSource::new(file, name, size, digest);
        self.import_staged(lease, &args.workspace_path, operation, source)
            .await
    }

    async fn import_staged(
        &self,
        lease: &mut ProjectLease<'_>,
        workspace_path: &str,
        operation: ImportOperation,
        mut source: StagedSource,
    ) -> Result<Value, EngineError> {
        let (begun, stage) = begin_stage(lease, &source.name, source.size, &source.digest).await?;
        let upload = StageUpload {
            file: &mut source.file,
            size: source.size,
            digest: &source.digest,
        };
        let result = perform_staged_import(lease, &begun, &stage, upload, operation).await;
        let cleanup = cleanup_stage(lease, &stage).await;
        import_outcome(result, workspace_path, &source.digest, &stage, cleanup)
    }

    pub async fn export_program(
        &self,
        pool: &ProjectPool,
        args: ExportProgram,
    ) -> Result<Value, EngineError> {
        self.export(
            pool,
            &args.project_id,
            ExportTarget {
                workspace_path: &args.workspace_path,
                overwrite: args.overwrite,
                program: Some(&args.program_name),
            },
        )
        .await
    }

    pub async fn archive_project(
        &self,
        pool: &ProjectPool,
        args: ArchiveProject,
    ) -> Result<Value, EngineError> {
        self.export(
            pool,
            &args.project_id,
            ExportTarget {
                workspace_path: &args.workspace_path,
                overwrite: args.overwrite,
                program: None,
            },
        )
        .await
    }

    fn export_directory(&self, parent: &Path) -> Result<Dir, EngineError> {
        if parent.as_os_str().is_empty() {
            return self.root.try_clone().map_err(filesystem);
        }
        self.root.create_dir_all(parent).map_err(filesystem)?;
        self.root.open_dir(parent).map_err(filesystem)
    }

    fn export_destination(
        &self,
        path: &str,
        overwrite: bool,
    ) -> Result<ExportDestination, EngineError> {
        let relative = self.relative(path)?;
        let name = relative
            .file_name()
            .ok_or(EngineError::Invalid("destination"))?
            .to_os_string();
        let parent = relative.parent().unwrap_or(Path::new(""));
        let dir = self.export_directory(parent)?;
        verify_destination(&dir, &name, overwrite)?;
        Ok(ExportDestination {
            temp: TemporaryOutput::new(dir)?,
            name,
            overwrite,
        })
    }

    async fn export(
        &self,
        pool: &ProjectPool,
        id: &str,
        target: ExportTarget<'_>,
    ) -> Result<Value, EngineError> {
        let destination = self.export_destination(target.workspace_path, target.overwrite)?;
        let mut lease = pool.lease(id).await?;
        self.export_to_destination(&mut lease, target, destination)
            .await
    }

    pub(crate) async fn export_program_leased(
        &self,
        lease: &mut ProjectLease<'_>,
        args: ExportProgram,
    ) -> Result<Value, EngineError> {
        if lease.project_id()? != args.project_id {
            return Err(EngineError::Invalid("Wrong export project lease"));
        }
        let target = ExportTarget {
            workspace_path: &args.workspace_path,
            overwrite: args.overwrite,
            program: Some(&args.program_name),
        };
        let destination = self.export_destination(target.workspace_path, target.overwrite)?;
        self.export_to_destination(lease, target, destination).await
    }

    async fn export_to_destination(
        &self,
        lease: &mut ProjectLease<'_>,
        target: ExportTarget<'_>,
        mut destination: ExportDestination,
    ) -> Result<Value, EngineError> {
        let output = request_native_export(lease, target.program).await?;
        let artifact = field(&output, "path")?.to_owned();
        let (size, digest) = destination
            .receive(lease, &output, &artifact, self.max_bytes)
            .await?;
        let deleted = delete_native_export(lease, &artifact).await;
        Ok(ExportReceipt {
            path: target.workspace_path,
            name: &destination.name,
            artifact: &artifact,
            size,
            digest: &digest,
            deleted,
        }
        .into_value())
    }
}

// The target name, open temporary descriptor and overwrite policy form
// one publication boundary. A failed transfer never publishes a partial file.
struct ExportDestination {
    temp: TemporaryOutput,
    name: std::ffi::OsString,
    overwrite: bool,
}

impl ExportDestination {
    async fn receive(
        &mut self,
        lease: &mut ProjectLease<'_>,
        output: &Value,
        artifact: &str,
        max_bytes: u64,
    ) -> Result<(u64, String), EngineError> {
        let receipt = download_native_export(lease, &mut self.temp, output, artifact, max_bytes)
            .await
            .and_then(|receipt| {
                self.temp.publish(&self.name, self.overwrite)?;
                Ok(receipt)
            });
        receipt.map_err(|error| {
            EngineError::TransferIncomplete(format!(
                "{error}; native export retained at {artifact}"
            ))
        })
    }
}

// A checkpoint is accepted only when its job UUID, function-derived name,
// bounded byte count and durable-prefix marker agree.
struct CheckpointPath {
    directory: [String; 2],
    name: String,
    size: u64,
    prefix: bool,
}

impl CheckpointPath {
    fn verify(artifact: &Value, program_path: &str, max_bytes: u64) -> Result<Self, EngineError> {
        let path = field(artifact, "workspace_path")?;
        let size = number(artifact, "size_bytes")?;
        let parts = path.split('/').collect::<Vec<_>>();
        let prefix = artifact["durable_prefix"] == true;
        let name = checkpoint_name(program_path, prefix);
        check_checkpoint_path(&parts, &name, size, max_bytes)?;
        Ok(Self {
            directory: [parts[0].into(), parts[1].into()],
            name,
            size,
            prefix,
        })
    }
}

fn checkpoint_name(program_path: &str, prefix: bool) -> String {
    let mut name = format!("{:x}.ndjson", Sha256::digest(program_path.as_bytes()));
    if prefix {
        name.push_str(".partial");
    }
    name
}

fn check_checkpoint_path(
    parts: &[&str],
    name: &str,
    size: u64,
    max_bytes: u64,
) -> Result<(), EngineError> {
    if parts.len() != 3
        || parts[0] != "analysis-results"
        || Uuid::parse_str(parts[1]).is_err()
        || parts[2] != name
        || size == 0
        || size > max_bytes.min(256 * 1024 * 1024)
    {
        return Err(EngineError::Invalid(
            "Invalid project export checkpoint path or size",
        ));
    }
    Ok(())
}

fn checkpoint_read_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

fn valid_checkpoint_size(
    metadata: &cap_std::fs::Metadata,
    checkpoint: &CheckpointPath,
    max_bytes: u64,
) -> bool {
    metadata.is_file()
        && metadata.len() >= checkpoint.size
        && (checkpoint.prefix || metadata.len() == checkpoint.size)
        && metadata.len() <= max_bytes.min(256 * 1024 * 1024)
}

fn open_checkpoint_file(
    dir: &Dir,
    checkpoint: &CheckpointPath,
    max_bytes: u64,
) -> Result<tokio::fs::File, EngineError> {
    if !dir
        .symlink_metadata(&checkpoint.name)
        .map_err(filesystem)?
        .is_file()
    {
        return Err(EngineError::Invalid(
            "Invalid project export checkpoint file",
        ));
    }
    let file = dir
        .open_with(&checkpoint.name, &checkpoint_read_options())
        .map_err(filesystem)?;
    if !valid_checkpoint_size(&file.metadata().map_err(filesystem)?, checkpoint, max_bytes) {
        return Err(EngineError::Invalid(
            "Project export checkpoint size changed",
        ));
    }
    Ok(tokio::fs::File::from_std(file.into_std()))
}

// Destination validation must precede any native export request.
fn verify_destination(
    dir: &Dir,
    name: &std::ffi::OsStr,
    overwrite: bool,
) -> Result<(), EngineError> {
    match dir.symlink_metadata(name) {
        Ok(meta) if !overwrite || !meta.is_file() => Err(EngineError::Invalid(
            "destination exists or is not a regular file",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(filesystem(error)),
    }
}

fn selected_export_operation(
    program: Option<&str>,
    args: &mut Arguments,
) -> Result<&'static str, EngineError> {
    match program {
        Some(name) if name.trim().is_empty() => Err(EngineError::Invalid("program_name")),
        Some(name) => {
            args.insert("program_name".into(), json!(name));
            Ok("/export_program")
        }
        None => Ok("/archive_project"),
    }
}

fn export_request(
    storage: &Value,
    program: Option<&str>,
) -> Result<(&'static str, Arguments, String), EngineError> {
    let root = field(&storage["file_root"], "path")?;
    if !Path::new(root).is_absolute() {
        return Err(EngineError::InvalidResponse);
    }
    let output_dir = format!("{}/exports", root.trim_end_matches('/'));
    let suffix = if program.is_some() { "gzf" } else { "gar" };
    let output_name = format!("analyzer-{}.{suffix}", Uuid::new_v4());
    let expected = format!("{output_dir}/{output_name}");
    let mut args = body(json!({"output_dir":output_dir,"output_name":output_name}));
    let endpoint = selected_export_operation(program, &mut args)?;
    Ok((endpoint, args, expected))
}

async fn request_native_export(
    lease: &mut ProjectLease<'_>,
    program: Option<&str>,
) -> Result<Value, EngineError> {
    let storage = lease
        .request(NativeCall {
            method: Method::GET,
            path: "/get_storage_info",
            query: &BTreeMap::new(),
            body: None,
            timeout: REQUEST,
        })
        .await?;
    let (endpoint, args, expected) = export_request(&storage, program)?;
    let output = lease.post(endpoint, args, LONG).await?;
    if field(&output, "path")? != expected {
        return Err(EngineError::InvalidResponse);
    }
    Ok(output)
}

fn valid_export_chunk_metadata(
    chunk: &Value,
    offset: u64,
    size: u64,
    bytes: usize,
    eof: bool,
) -> Result<bool, EngineError> {
    let next = offset + bytes as u64;
    Ok(bytes <= CHUNK
        && number(chunk, "offset")? == offset
        && number(chunk, "bytes_read")? == bytes as u64
        && number(chunk, "next_offset")? == next
        && number(chunk, "size_bytes")? == size
        && next <= size
        && eof == (next == size)
        && (bytes > 0 || eof))
}

fn validated_export_chunk(
    chunk: &Value,
    offset: u64,
    size: u64,
) -> Result<(Vec<u8>, bool), EngineError> {
    let encoded = chunk["data_base64"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?;
    let data = STANDARD
        .decode(encoded)
        .map_err(|_| EngineError::InvalidResponse)?;
    let eof = chunk["eof"].as_bool().ok_or(EngineError::InvalidResponse)?;
    if !valid_export_chunk_metadata(chunk, offset, size, data.len(), eof)? {
        return Err(EngineError::InvalidResponse);
    }
    Ok((data, eof))
}

async fn read_export_chunk(
    lease: &mut ProjectLease<'_>,
    artifact: &str,
    offset: u64,
    size: u64,
) -> Result<(Vec<u8>, bool), EngineError> {
    let chunk = lease
        .post(
            "/artifact_file_read",
            body(json!({
                "path":artifact,"offset":offset,"length":CHUNK
            })),
            REQUEST,
        )
        .await?;
    validated_export_chunk(&chunk, offset, size)
}

async fn receive_native_bytes(
    lease: &mut ProjectLease<'_>,
    temp: &mut TemporaryOutput,
    artifact: &str,
    size: u64,
) -> Result<String, EngineError> {
    let mut offset = 0;
    let mut hash = Sha256::new();
    loop {
        let (data, eof) = read_export_chunk(lease, artifact, offset, size).await?;
        temp.file.write_all(&data).await.map_err(filesystem)?;
        hash.update(&data);
        offset += data.len() as u64;
        if eof {
            break;
        }
    }
    temp.file.flush().await.map_err(filesystem)?;
    temp.file.sync_all().await.map_err(filesystem)?;
    Ok(format!("{:x}", hash.finalize()))
}

async fn download_native_export(
    lease: &mut ProjectLease<'_>,
    temp: &mut TemporaryOutput,
    output: &Value,
    artifact: &str,
    max_bytes: u64,
) -> Result<(u64, String), EngineError> {
    if output.get("success") != Some(&Value::Bool(true)) {
        return Err(EngineError::InvalidResponse);
    }
    let size = number(output, "size_bytes")?;
    if size > max_bytes {
        return Err(EngineError::CallerRejected(
            "Export exceeds workspace limit; native artifact retained".into(),
        ));
    }
    Ok((
        size,
        receive_native_bytes(lease, temp, artifact, size).await?,
    ))
}

async fn delete_native_export(lease: &mut ProjectLease<'_>, artifact: &str) -> bool {
    matches!(
        lease.post("/artifact_file_delete",
            body(json!({"path":artifact})), REQUEST).await,
        Ok(value) if value.get("deleted") == Some(&Value::Bool(true))
    )
}

struct ExportReceipt<'a> {
    path: &'a str,
    name: &'a std::ffi::OsStr,
    artifact: &'a str,
    size: u64,
    digest: &'a str,
    deleted: bool,
}

impl ExportReceipt<'_> {
    fn into_value(self) -> Value {
        json!({
            "path":self.path,"name":self.name.to_string_lossy(),"type":"file",
            "size_bytes":self.size,"sha256":self.digest,
            "source_artifact_path":self.artifact,"source_deleted":self.deleted,
            "source_cleanup_error":if self.deleted { "" } else {
                "Native export cleanup not confirmed"
            }
        })
    }
}

// Directory-relative create/publish avoids a symlink substitution between
// path validation and I/O; no-clobber publication is a single hard-link action.
struct TemporaryOutput {
    dir: Dir,
    name: String,
    file: tokio::fs::File,
    retain: bool,
}
impl TemporaryOutput {
    fn new(dir: Dir) -> Result<Self, EngineError> {
        Self::new_named(dir, format!(".analyzer-{}.part", Uuid::new_v4()), false)
    }
    fn new_named(dir: Dir, name: String, retain: bool) -> Result<Self, EngineError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = dir.open_with(&name, &options).map_err(filesystem)?;
        Ok(Self {
            dir,
            name,
            file: tokio::fs::File::from_std(file.into_std()),
            retain,
        })
    }
    fn publish(&self, name: &std::ffi::OsStr, overwrite: bool) -> Result<(), EngineError> {
        if overwrite {
            self.dir.rename(&self.name, &self.dir, name)
        } else {
            self.dir.hard_link(&self.name, &self.dir, name)
        }
        .map_err(filesystem)
    }
}
impl Drop for TemporaryOutput {
    fn drop(&mut self) {
        if !self.retain {
            let _ = self.dir.remove_file(&self.name);
        }
    }
}

pub(crate) struct ProjectOutput {
    temp: TemporaryOutput,
    path: String,
    name: String,
    hash: Sha256,
    bytes: u64,
    limit: u64,
}
impl ProjectOutput {
    pub(crate) async fn append(&mut self, value: &Value) -> Result<(), EngineError> {
        let mut bytes = serde_json::to_vec(value).map_err(|_| EngineError::InvalidResponse)?;
        bytes.push(b'\n');
        let total = self
            .bytes
            .checked_add(bytes.len() as u64)
            .filter(|n| *n <= self.limit)
            .ok_or_else(|| {
                EngineError::CallerRejected(
                    "Project C artifact exceeds per-program storage bound".into(),
                )
            })?;
        self.temp.file.write_all(&bytes).await.map_err(filesystem)?;
        self.hash.update(&bytes);
        self.bytes = total;
        Ok(())
    }
    pub(crate) async fn durable_prefix(&mut self) -> Result<Value, EngineError> {
        self.temp.file.flush().await.map_err(filesystem)?;
        self.temp.file.sync_data().await.map_err(filesystem)?;
        Ok(json!({"workspace_path":format!("{}.partial", self.path),
            "durable_prefix":true,"size_bytes":self.bytes,
            "sha256":format!("{:x}",self.hash.clone().finalize())}))
    }

    pub(crate) async fn publish(mut self) -> Result<Value, EngineError> {
        self.temp.file.flush().await.map_err(filesystem)?;
        self.temp.file.sync_all().await.map_err(filesystem)?;
        self.temp.publish(std::ffi::OsStr::new(&self.name), false)?;
        crate::jobs::sync_directory(&self.temp.dir)?;
        Ok(json!({"workspace_path":self.path,"size_bytes":self.bytes,
            "sha256":format!("{:x}",self.hash.finalize())}))
    }
}

#[cfg(test)]
mod transfer_contract_tests {
    use super::*;

    fn native_chunk(offset: u64, size: u64, data: &[u8], eof: bool) -> Value {
        json!({
            "offset":offset,"bytes_read":data.len(),"next_offset":offset + data.len() as u64,
            "size_bytes":size,"data_base64":STANDARD.encode(data),"eof":eof
        })
    }

    #[test]
    fn native_export_accepts_exact_final_and_empty_chunks() {
        let last = native_chunk(2, 4, b"cd", true);
        let empty = native_chunk(0, 0, b"", true);
        assert_eq!(
            validated_export_chunk(&last, 2, 4).unwrap(),
            (b"cd".to_vec(), true)
        );
        assert_eq!(
            validated_export_chunk(&empty, 0, 0).unwrap(),
            (Vec::new(), true)
        );
    }

    #[test]
    fn native_export_rejects_bad_offset_eof_and_unfinished_zero_chunk() {
        let wrong_offset = native_chunk(1, 4, b"ab", false);
        let early_eof = native_chunk(0, 4, b"ab", true);
        let stalled = native_chunk(0, 4, b"", false);
        assert!(validated_export_chunk(&wrong_offset, 0, 4).is_err());
        assert!(validated_export_chunk(&early_eof, 0, 4).is_err());
        assert!(validated_export_chunk(&stalled, 0, 4).is_err());
    }

    #[test]
    fn native_export_rejects_incorrect_length_and_encoding() {
        let mut incorrect = native_chunk(0, 2, b"ab", true);
        incorrect["bytes_read"] = json!(1);
        let mut invalid_base64 = native_chunk(0, 2, b"ab", true);
        invalid_base64["data_base64"] = json!("@");
        assert!(validated_export_chunk(&incorrect, 0, 2).is_err());
        assert!(validated_export_chunk(&invalid_base64, 0, 2).is_err());
    }

    #[test]
    fn staged_upload_requires_exact_confirmed_digest_and_offset() {
        let digest = "a".repeat(64);
        let valid = json!({"stage_id":"stage","next_offset":2,
            "sha256":digest,"committed":true,"path":"/staged"});
        assert_eq!(
            confirmed_stage_finish(&valid, "stage", 2, &digest).unwrap(),
            "/staged"
        );
        let mut changed = valid.clone();
        changed["committed"] = json!(false);
        assert!(confirmed_stage_finish(&changed, "stage", 2, &digest).is_err());
    }

    #[test]
    fn firmware_inventory_requires_complete_native_scope_evidence() {
        let digest = "b".repeat(64);
        let valid = json!({"container_sha256":digest,"filesystem_type":"fv",
            "native_traversal_complete":true,"corpus_complete":false,
            "section_count":1,"sections":[{"name":"module"}]});
        assert!(verify_firmware_inventory(&valid, &digest).is_ok());
        let mut changed = valid.clone();
        changed["section_count"] = json!(2);
        assert!(verify_firmware_inventory(&changed, &digest).is_err());
    }

    #[test]
    fn firmware_section_requires_exact_native_identity() {
        let digest = json!("c".repeat(64));
        let path = "/firmware/a/b/c/module-d";
        let valid = json!({"source_sha256":digest,"verified":true,
            "corpus_complete":false,"reused":false,"path":path,
            "domain_file_id":"file","language":"x86"});
        assert!(verify_firmware_section(&valid, Some(&digest), Some(path)).is_ok());
        let mut changed = valid.clone();
        changed["domain_file_id"] = json!("");
        assert!(verify_firmware_section(&changed, Some(&digest), Some(path)).is_err());
    }
}
