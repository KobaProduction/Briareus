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
    engine::{Arguments, EngineError},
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
    crate::project_analysis::request(lease, Method::POST, path, &[], Some(args), timeout).await
}

pub(crate) async fn upload_stage(
    lease: &mut ProjectLease<'_>,
    begun: &Value,
    stage: &str,
    file: &mut tokio::fs::File,
    size: u64,
    digest: &str,
) -> Result<String, EngineError> {
    let chunk = number(begun, "chunk_bytes")?.min(CHUNK as u64) as usize;
    if chunk == 0 || number(begun, "next_offset")? != 0 || number(begun, "expected_size")? != size {
        return Err(EngineError::InvalidResponse);
    }
    let mut buffer = vec![0; chunk];
    let mut offset = 0;
    while offset < size {
        let count = file.read(&mut buffer).await.map_err(filesystem)?;
        if count == 0 || offset + count as u64 > size {
            return Err(EngineError::Invalid("source changed during transfer"));
        }
        let response=stage_post(lease,"/artifact_stage_write",body(json!({"stage_id":stage,"offset":offset,"data_base64":STANDARD.encode(&buffer[..count])})),REQUEST).await?;
        offset += count as u64;
        if field(&response, "stage_id")? != stage || number(&response, "next_offset")? != offset {
            return Err(EngineError::InvalidResponse);
        }
    }
    if file.read(&mut buffer[..1]).await.map_err(filesystem)? != 0 {
        return Err(EngineError::Invalid("source grew during transfer"));
    }
    let finished = stage_post(
        lease,
        "/artifact_stage_finish",
        body(json!({"stage_id":stage})),
        LONG,
    )
    .await?;
    if field(&finished, "stage_id")? != stage
        || number(&finished, "next_offset")? != size
        || field(&finished, "sha256")? != digest
        || finished.get("committed") != Some(&Value::Bool(true))
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(field(&finished, "path")?.to_owned())
}

pub(crate) async fn cleanup_stage(lease: &mut ProjectLease<'_>, stage: &str) -> &'static str {
    if lease.confirmed() {
        match stage_post(
            lease,
            "/artifact_stage_cancel",
            body(json!({"stage_id":stage})),
            REQUEST,
        )
        .await
        {
            Ok(v)
                if v["stage_id"] == stage
                    && (v.get("cancelled") == Some(&Value::Bool(true))
                        || v.get("already_absent") == Some(&Value::Bool(true))) =>
            {
                ""
            }
            _ => "Stage cleanup not confirmed",
        }
    } else {
        "Stage retained: native request outcome unknown"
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

    pub(crate) async fn input_limited(
        &self,
        path: &str,
        limit: u64,
    ) -> Result<(tokio::fs::File, String, u64, String), EngineError> {
        let relative = self.relative(path)?;
        let name = relative
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(EngineError::Invalid("filename"))?
            .to_owned();
        if !self.root.metadata(&relative).map_err(filesystem)?.is_file() {
            return Err(EngineError::Invalid(
                "workspace input must be a regular file",
            ));
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = self
            .root
            .open_with(&relative, &options)
            .map_err(filesystem)?;
        let metadata = file.metadata().map_err(filesystem)?;
        if !metadata.is_file() || metadata.len() > self.max_bytes.min(limit) {
            return Err(EngineError::Invalid("workspace file type or size"));
        }
        let size = metadata.len();
        let mut file = tokio::fs::File::from_std(file.into_std());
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
        file.rewind().await.map_err(filesystem)?;
        Ok((file, name, size, format!("{:x}", hash.finalize())))
    }

    /// One immutable result per program in a job-scoped workspace directory.
    /// No user-supplied filenames and no replacement of previous evidence.
    pub(crate) fn project_output(
        &self,
        job: Uuid,
        program_path: &str,
        remaining_bytes: u64,
    ) -> Result<ProjectOutput, EngineError> {
        let directory = format!("analysis-results/{job}");
        let mut dir = self.root.try_clone().map_err(filesystem)?;
        for component in ["analysis-results", &job.to_string()] {
            match dir.create_dir(component) {
                Ok(()) => crate::jobs::sync_directory(&dir)?,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(filesystem(e)),
            }
            let meta = dir.symlink_metadata(component).map_err(filesystem)?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(EngineError::Invalid("Invalid project export directory"));
            }
            dir = dir.open_dir(component).map_err(filesystem)?;
        }
        let name = format!("{:x}.ndjson", Sha256::digest(program_path.as_bytes()));
        let path = format!("{directory}/{name}");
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
        let path = field(artifact, "workspace_path")?;
        let size = number(artifact, "size_bytes")?;
        let parts: Vec<_> = path.split('/').collect();
        let prefix = artifact["durable_prefix"] == true;
        let mut name = format!("{:x}.ndjson", Sha256::digest(program_path.as_bytes()));
        if prefix {
            name.push_str(".partial");
        }
        if parts.len() != 3
            || parts[0] != "analysis-results"
            || Uuid::parse_str(parts[1]).is_err()
            || parts[2] != name
            || size == 0
            || size > self.max_bytes.min(256 * 1024 * 1024)
        {
            return Err(EngineError::Invalid(
                "Invalid project export checkpoint path or size",
            ));
        }
        let mut dir = self.root.try_clone().map_err(filesystem)?;
        for component in &parts[..2] {
            let meta = dir.symlink_metadata(component).map_err(filesystem)?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(EngineError::Invalid(
                    "Invalid project export checkpoint directory",
                ));
            }
            dir = dir.open_dir(component).map_err(filesystem)?;
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        if !dir.symlink_metadata(&name).map_err(filesystem)?.is_file() {
            return Err(EngineError::Invalid(
                "Invalid project export checkpoint file",
            ));
        }
        let file = dir.open_with(&name, &options).map_err(filesystem)?;
        let meta = file.metadata().map_err(filesystem)?;
        if !meta.is_file()
            || meta.len() < size
            || (!prefix && meta.len() != size)
            || meta.len() > self.max_bytes.min(256 * 1024 * 1024)
        {
            return Err(EngineError::Invalid(
                "Project export checkpoint size changed",
            ));
        }
        Ok(tokio::fs::File::from_std(file.into_std()))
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
            "/import_file",
            "file_path",
            body(
                json!({"project_folder":args.project_folder,"language":args.language,
                "compiler_spec":args.compiler_spec,"auto_analyze":args.auto_analyze}),
            ),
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
            "/inventory_firmware_container",
            "file_path",
            Arguments::new(),
        )
        .await
    }

    pub async fn import_firmware_section(
        &self,
        pool: &ProjectPool,
        args: ImportFirmwareSection,
    ) -> Result<Value, EngineError> {
        let sha = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if !sha(&args.container_sha256)
            || !sha(&args.section_sha256)
            || args.section_path.is_empty()
            || args.section_path.len() > 4096
        {
            return Err(EngineError::Invalid("exact firmware section identity"));
        }
        self.import(pool, &args.project_id, &args.workspace_path, "/import_firmware_section", "file_path",
            body(json!({"sha256":args.container_sha256,"section_path":args.section_path,"section_sha256":args.section_sha256}))).await
    }

    pub async fn import_program(
        &self,
        pool: &ProjectPool,
        args: ImportProgram,
    ) -> Result<Value, EngineError> {
        self.import(pool,&args.project_id,&args.workspace_path,"/import_program","gzf_path",
            body(json!({"target_folder":args.target_folder,"target_name":args.target_name,"overwrite":args.overwrite}))).await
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
            "/restore_project",
            "gar_path",
            body(json!({"project_name":args.project_name,"parent_dir":args.parent_dir})),
        )
        .await
    }

    async fn import(
        &self,
        pool: &ProjectPool,
        id: &str,
        workspace_path: &str,
        endpoint: &str,
        path_key: &str,
        mut args: Arguments,
    ) -> Result<Value, EngineError> {
        let firmware = matches!(
            endpoint,
            "/inventory_firmware_container" | "/import_firmware_section"
        );
        let (mut file, name, size, digest) = self
            .input_limited(
                workspace_path,
                if firmware {
                    256 * 1024 * 1024
                } else {
                    self.max_bytes
                },
            )
            .await?;
        if matches!(
            endpoint,
            "/inventory_firmware_container" | "/import_firmware_section"
        ) {
            if size > 256 * 1024 * 1024 {
                return Err(EngineError::Invalid("firmware input exceeds limit"));
            }
            if endpoint == "/import_firmware_section" && args.get("sha256") != Some(&json!(digest))
            {
                return Err(EngineError::Invalid(
                    "firmware source digest differs from inventory",
                ));
            }
            args.insert("sha256".into(), json!(digest));
        }
        let mut lease = pool.lease(id).await?;
        let begun = stage_post(
            &mut lease,
            "/artifact_stage_begin",
            body(json!({"name":name,"size_bytes":size,"sha256":digest})),
            REQUEST,
        )
        .await?;
        let stage = field(&begun, "stage_id")?.to_owned();
        if Uuid::parse_str(&stage).is_err() {
            return Err(EngineError::InvalidResponse);
        }
        let result = async {
            let path = upload_stage(&mut lease, &begun, &stage, &mut file, size, &digest).await?;
            args.insert(path_key.into(), json!(path));
            if endpoint == "/restore_project" {
                lease.restore(args, LONG).await
            } else {
                let expected_section = args.get("section_sha256").cloned();
                let expected_path = args.get("section_path").and_then(Value::as_str).map(|p| {
                    let key = format!("{:x}", Sha256::digest(p.as_bytes()));
                    format!(
                        "/firmware/{}/{}/{}/module-{}",
                        &digest[..32],
                        &digest[32..],
                        &key[..32],
                        &key[32..]
                    )
                });
                let result = lease.post(endpoint, args, LONG).await?;
                if result.get("success") != Some(&Value::Bool(true)) {
                    return Err(EngineError::InvalidResponse);
                }
                if endpoint == "/inventory_firmware_container"
                    && (result["container_sha256"] != digest
                        || result["filesystem_type"] != "fv"
                        || result["native_traversal_complete"] != true
                        || result["corpus_complete"] != false
                        || result["sections"].as_array().is_none_or(|rows| {
                            rows.len() > 4096
                                || result["section_count"].as_u64() != Some(rows.len() as u64)
                        }))
                {
                    return Err(EngineError::InvalidResponse);
                }
                if endpoint == "/import_firmware_section"
                    && (result.get("source_sha256") != expected_section.as_ref()
                        || result["verified"] != true
                        || result["corpus_complete"] != false
                        || result["reused"].as_bool().is_none()
                        || result["path"].as_str() != expected_path.as_deref()
                        || ["domain_file_id", "language"].iter().any(|k| {
                            result[*k]
                                .as_str()
                                .is_none_or(|v| v.is_empty() || v.len() > 1024)
                        }))
                {
                    return Err(EngineError::InvalidResponse);
                }
                Ok(result)
            }
        }
        .await;
        let cleanup = cleanup_stage(&mut lease, &stage).await;
        match result {
            Ok(value) => Ok(
                json!({"workspace_path":workspace_path,"sha256":digest,"transfer_method":"native_rest_stage",
                "direct_upload_error":"","result":value,"transfer_cleanup_error":cleanup}),
            ),
            Err(error) if cleanup.is_empty() => Err(error),
            Err(error) => Err(EngineError::TransferIncomplete(format!(
                "{error}; {cleanup}; stage_id={stage}"
            ))),
        }
    }

    pub async fn export_program(
        &self,
        pool: &ProjectPool,
        args: ExportProgram,
    ) -> Result<Value, EngineError> {
        self.export(
            pool,
            &args.project_id,
            &args.workspace_path,
            args.overwrite,
            Some(&args.program_name),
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
            &args.workspace_path,
            args.overwrite,
            None,
        )
        .await
    }

    async fn export(
        &self,
        pool: &ProjectPool,
        id: &str,
        path: &str,
        overwrite: bool,
        program: Option<&str>,
    ) -> Result<Value, EngineError> {
        let relative = self.relative(path)?;
        let name = relative
            .file_name()
            .ok_or(EngineError::Invalid("destination"))?;
        let parent = relative.parent().unwrap_or(Path::new(""));
        if !parent.as_os_str().is_empty() {
            self.root.create_dir_all(parent).map_err(filesystem)?;
        }
        let dir = if parent.as_os_str().is_empty() {
            self.root.try_clone()
        } else {
            self.root.open_dir(parent)
        }
        .map_err(filesystem)?;
        match dir.symlink_metadata(name) {
            Ok(meta) if !overwrite || !meta.is_file() => {
                return Err(EngineError::Invalid(
                    "destination exists or is not a regular file",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(filesystem(error)),
        }
        let mut temp = TemporaryOutput::new(dir)?;
        let mut lease = pool.lease(id).await?;
        let storage = lease
            .request(
                Method::GET,
                "/get_storage_info",
                &BTreeMap::new(),
                None,
                REQUEST,
            )
            .await?;
        let root = field(&storage["file_root"], "path")?;
        if !Path::new(root).is_absolute() {
            return Err(EngineError::InvalidResponse);
        }
        let output_dir = format!("{}/exports", root.trim_end_matches('/'));
        let suffix = if program.is_some() { "gzf" } else { "gar" };
        let output_name = format!("analyzer-{}.{suffix}", Uuid::new_v4());
        let expected = format!("{output_dir}/{output_name}");
        let mut args = body(json!({"output_dir":output_dir,"output_name":output_name}));
        let endpoint = if let Some(program) = program {
            if program.trim().is_empty() {
                return Err(EngineError::Invalid("program_name"));
            }
            args.insert("program_name".into(), json!(program));
            "/export_program"
        } else {
            "/archive_project"
        };
        let output = lease.post(endpoint, args, LONG).await?;
        let artifact = field(&output, "path")?;
        if artifact != expected {
            return Err(EngineError::InvalidResponse);
        }
        let copied = async {
            if output.get("success") != Some(&Value::Bool(true)) {
                return Err(EngineError::InvalidResponse);
            }
            let size = number(&output, "size_bytes")?;
            if size > self.max_bytes {
                return Err(EngineError::CallerRejected(
                    "Export exceeds workspace limit; native artifact retained".into(),
                ));
            }
            let mut offset = 0;
            let mut hash = Sha256::new();
            loop {
                let chunk = lease
                    .post(
                        "/artifact_file_read",
                        body(json!({"path":artifact,"offset":offset,"length":CHUNK})),
                        REQUEST,
                    )
                    .await?;
                let data = STANDARD
                    .decode(
                        chunk["data_base64"]
                            .as_str()
                            .ok_or(EngineError::InvalidResponse)?,
                    )
                    .map_err(|_| EngineError::InvalidResponse)?;
                let next = offset + data.len() as u64;
                let eof = chunk["eof"].as_bool().ok_or(EngineError::InvalidResponse)?;
                if data.len() > CHUNK
                    || number(&chunk, "offset")? != offset
                    || number(&chunk, "bytes_read")? != data.len() as u64
                    || number(&chunk, "next_offset")? != next
                    || number(&chunk, "size_bytes")? != size
                    || next > size
                    || eof != (next == size)
                    || (data.is_empty() && !eof)
                {
                    return Err(EngineError::InvalidResponse);
                }
                temp.file.write_all(&data).await.map_err(filesystem)?;
                hash.update(&data);
                offset = next;
                if eof {
                    break;
                }
            }
            temp.file.flush().await.map_err(filesystem)?;
            temp.file.sync_all().await.map_err(filesystem)?;
            temp.publish(name, overwrite)?;
            Ok::<_, EngineError>((size, format!("{:x}", hash.finalize())))
        }
        .await;
        let (size, digest) = copied.map_err(|error| {
            EngineError::TransferIncomplete(format!(
                "{error}; native export retained at {artifact}"
            ))
        })?;
        let deleted = matches!(lease.post("/artifact_file_delete",body(json!({"path":artifact})),REQUEST).await,
            Ok(v) if v.get("deleted")==Some(&Value::Bool(true)));
        Ok(
            json!({"path":path,"name":name.to_string_lossy(),"type":"file","size_bytes":size,"sha256":digest,
            "source_artifact_path":artifact,"source_deleted":deleted,"source_cleanup_error":if deleted{""}else{"Native export cleanup not confirmed"}}),
        )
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
