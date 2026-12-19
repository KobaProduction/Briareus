//! Shared admission, isolated environment and Unix process-group supervision.
use crate::rejection::{RequestRejected, require_request};
use crate::{
    settings::{Policy, Settings},
    workspace::{Workspace, project_identifier},
};
use anyhow::Result;
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::oneshot,
    time::{Instant, sleep, timeout},
};

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[derive(Clone, Default)]
pub struct Admission(Arc<Mutex<usize>>);
pub struct Slot(Admission);
impl Admission {
    pub fn acquire(&self, limit: usize) -> Result<Slot> {
        let mut active = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("process admission unavailable"))?;
        require_request!(*active < limit, "terminal process limit reached ({limit})");
        *active += 1;
        Ok(Slot(self.clone()))
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.0.lock() {
            *active -= 1;
        }
    }
}

#[derive(Clone)]
pub struct ProcessRuntime {
    pub workspace: Workspace,
    pub settings: Arc<Settings>,
    pub admission: Admission,
}
// Derived terminal defaults are private to the Server owner; explicit
// request env overrides are validated *before* managed toolchain admission.
fn base_environment(settings: &Settings) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("HOME".into(), settings.home.to_string_lossy().into_owned()),
        ("PATH".into(), settings.path.clone()),
        ("LANG".into(), settings.lang.clone()),
        ("TERM".into(), settings.term.clone()),
    ])
}

fn cache_retention_environment(env: &mut BTreeMap<String, String>, settings: &Settings) {
    for (name, value) in [
        (
            "TERMINAL_BUILD_CACHE_RETENTION_HOURS",
            settings.build_cache_retention.hours.to_string(),
        ),
        (
            "TERMINAL_BUILD_CACHE_CLEANUP_BATCH_SIZE",
            settings.build_cache_retention.batch.to_string(),
        ),
        (
            "TERMINAL_BUILD_CACHE_SOFT_FREE_GIB",
            settings.build_cache_retention.soft_free_gib.to_string(),
        ),
    ] {
        env.insert(name.into(), value);
    }
}

fn cache_policy_environment(env: &mut BTreeMap<String, String>, settings: &Settings) {
    cache_retention_environment(env, settings);
    env.insert(
        "TERMINAL_SCCACHE_ENABLED".into(),
        settings.sccache_enabled.to_string(),
    );
    env.insert(
        "TERMINAL_SCCACHE_CACHE_SIZE_GIB".into(),
        settings.sccache_cache_size_gib.to_string(),
    );
}

fn populate_build_temp_environment(
    env: &mut BTreeMap<String, String>,
    settings: &Settings,
    root: &Path,
) {
    if settings.require_separate_cache_fs {
        env.insert(
            "BRIAREUS_SERVER_REQUIRE_SEPARATE_CACHE_FS".into(),
            "1".into(),
        );
    }
    for key in ["TMPDIR", "GOTMPDIR"] {
        env.insert(key.into(), root.join("tmp").to_string_lossy().into_owned());
    }
}

fn populate_cache_environment(
    env: &mut BTreeMap<String, String>,
    settings: &Settings,
    workspace: &Path,
    root: &Path,
) {
    env.insert(
        "BRIAREUS_SERVER_WORKSPACE".into(),
        workspace.to_string_lossy().into_owned(),
    );
    env.insert(
        "BRIAREUS_SERVER_CACHE_ROOT".into(),
        root.to_string_lossy().into_owned(),
    );
    cache_policy_environment(env, settings);
    populate_build_temp_environment(env, settings, root);
    for (key, name) in cache_directory_names() {
        env.insert(key.into(), root.join(name).to_string_lossy().into_owned());
    }
}

fn cache_directory_names() -> [(&'static str, &'static str); 9] {
    [
        ("UV_CACHE_DIR", "uv"),
        ("PIP_CACHE_DIR", "pip"),
        ("BUN_INSTALL_CACHE_DIR", "bun"),
        ("npm_config_cache", "npm"),
        ("GOCACHE", "go-build"),
        ("GOMODCACHE", "go-mod"),
        ("CCACHE_DIR", "ccache"),
        ("SCCACHE_DIR", "sccache"),
        ("PLATFORMIO_CACHE_DIR", "platformio"),
    ]
}

fn populate_platformio_environment(env: &mut BTreeMap<String, String>, workspace: &Path) {
    for (name, key) in [
        ("packages", "PLATFORMIO_PACKAGES_DIR"),
        ("platforms", "PLATFORMIO_PLATFORMS_DIR"),
    ] {
        let path = workspace.join("toolchains/platformio").join(name);
        if path.is_dir() {
            env.insert(key.into(), path.to_string_lossy().into_owned());
        }
    }
}

fn apply_environment_overrides(
    env: &mut BTreeMap<String, String>,
    overrides: Option<BTreeMap<String, String>>,
) -> Result<()> {
    for (key, value) in overrides.unwrap_or_default() {
        require_request!(
            !key.is_empty() && !key.contains(['=', '\0']),
            "invalid environment variable name"
        );
        require_request!(!value.contains('\0'), "invalid environment value for {key}");
        env.insert(key, value);
    }
    Ok(())
}

fn sccache_config_root(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    env.get("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| {
        env.get("HOME")
            .map(|home| PathBuf::from(home).join(".config"))
    })
}

fn managed_sccache_allowed(env: &BTreeMap<String, String>, cache: &Path) -> bool {
    let custom = env.keys().any(|key| {
        key.starts_with("SCCACHE_") && !matches!(key.as_str(), "SCCACHE_DIR" | "SCCACHE_CACHE_SIZE")
    }) || sccache_config_root(env)
        .is_some_and(|path| path.join("sccache/config").exists());
    env.get("TERMINAL_SCCACHE_ENABLED")
        .is_some_and(|value| value == "true")
        && env
            .get("SCCACHE_DIR")
            .is_some_and(|value| Path::new(value) == cache.join("sccache"))
        && !custom
}

fn configure_managed_sccache(
    env: &mut BTreeMap<String, String>,
    settings: &Settings,
    cache: &Path,
) {
    if !managed_sccache_allowed(env, cache) {
        return;
    }
    env.insert("BRIAREUS_SERVER_SCCACHE_MANAGED".into(), "1".into());
    env.insert(
        "SCCACHE_SERVER_UDS".into(),
        cache.join(".sccache.sock").to_string_lossy().into_owned(),
    );
    for (key, value) in [
        ("SCCACHE_CONF", "/dev/null"),
        ("SCCACHE_CLIENT_SIDE", "1"),
        ("SCCACHE_ALLOW_INCREMENTAL", "1"),
        ("SCCACHE_IGNORE_SERVER_IO_ERROR", "1"),
    ] {
        env.insert(key.into(), value.into());
    }
    env.entry("SCCACHE_CACHE_SIZE".into())
        .or_insert_with(|| format!("{}G", settings.sccache_cache_size_gib));
}

fn configure_gradle_home(env: &mut BTreeMap<String, String>) {
    if let Some(home) = env.get("HOME") {
        let gradle = PathBuf::from(home).join(".gradle");
        env.entry("GRADLE_USER_HOME".into())
            .or_insert_with(|| gradle.to_string_lossy().into_owned());
    }
}

fn configure_native_jdk(env: &mut BTreeMap<String, String>, toolchains: &Path) {
    let java = toolchains.join("jdk21");
    if executable(&java.join("bin/java")) && executable(&java.join("bin/javac")) {
        env.entry("JAVA_HOME".into())
            .or_insert_with(|| java.to_string_lossy().into_owned());
    }
}

fn configure_native_android(env: &mut BTreeMap<String, String>, toolchains: &Path) {
    if env.contains_key("ANDROID_HOME") || env.contains_key("ANDROID_SDK_ROOT") {
        return;
    }
    for sdk in [toolchains.join("android-sdk"), toolchains.join("android")] {
        if executable(&sdk.join("platform-tools/adb")) && sdk.join("platforms").is_dir() {
            env.insert("ANDROID_HOME".into(), sdk.to_string_lossy().into_owned());
            break;
        }
    }
}

fn configure_cmake_cache(env: &mut BTreeMap<String, String>) {
    let available = env.get("PATH").is_some_and(|path| {
        std::env::split_paths(path)
            .any(|directory| directory.is_absolute() && executable(&directory.join("ccache")))
    });
    if available {
        for key in ["CMAKE_C_COMPILER_LAUNCHER", "CMAKE_CXX_COMPILER_LAUNCHER"] {
            env.entry(key.into()).or_insert_with(|| "ccache".into());
        }
    }
}

fn configure_native_build_defaults(env: &mut BTreeMap<String, String>, workspace: &Path) {
    // Native project wrappers retain explicit user-home and CLI overrides.
    configure_gradle_home(env);
    let toolchains = workspace.join("toolchains");
    configure_native_jdk(env, &toolchains);
    configure_native_android(env, &toolchains);
    configure_cmake_cache(env);
}

fn check_cache_filesystem(settings: &Settings, workspace: &Path) -> Result<()> {
    if !settings.require_separate_cache_fs {
        return Ok(());
    }
    let cache = settings
        .cache_root
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("separate build SSD is required"))?;
    anyhow::ensure!(
        cache.metadata()?.dev() != workspace.metadata()?.dev(),
        "separate build SSD unavailable: cache shares workspace filesystem"
    );
    Ok(())
}

impl ProcessRuntime {
    pub fn new(workspace: Workspace, settings: Settings) -> Result<Self> {
        check_cache_filesystem(&settings, workspace.root())?;
        std::fs::create_dir_all(workspace.resolve("projects", false)?)?;
        std::fs::create_dir_all(&settings.home)?;
        if let Some(cache) = &settings.cache_root {
            std::fs::create_dir_all(cache)?;
            let temp = cache.join("tmp");
            std::fs::create_dir_all(&temp)?;
            anyhow::ensure!(
                temp.symlink_metadata()?.is_dir(),
                "invalid temporary build directory"
            );
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            workspace,
            settings: Arc::new(settings),
            admission: Admission::default(),
        })
    }
    pub fn cwd(&self, id: &str, cwd: &str) -> Result<PathBuf> {
        let base = self.workspace.project_path(id)?;
        require_request!(base.is_dir(), "workspace not found: {id}");
        let candidate = base
            .join(cwd.trim())
            .canonicalize()
            .map_err(|error| -> anyhow::Error {
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) {
                    RequestRejected(format!("cwd is not a directory: {cwd}")).into()
                } else {
                    anyhow::Error::from(error)
                }
            })?;
        require_request!(candidate.starts_with(&base), "cwd escapes workspace");
        require_request!(candidate.is_dir(), "cwd is not a directory: {cwd}");
        Ok(candidate)
    }
    pub fn environment(
        &self,
        overrides: Option<BTreeMap<String, String>>,
    ) -> Result<BTreeMap<String, String>> {
        let mut env = base_environment(&self.settings);
        if let Some(cache) = &self.settings.cache_root {
            populate_cache_environment(&mut env, &self.settings, self.workspace.root(), cache);
        }
        populate_platformio_environment(&mut env, self.workspace.root());
        apply_environment_overrides(&mut env, overrides)?;
        if let Some(cache) = &self.settings.cache_root {
            configure_managed_sccache(&mut env, &self.settings, cache);
            configure_native_build_defaults(&mut env, self.workspace.root());
        }
        Ok(env)
    }
    pub fn command(
        &self,
        command: &str,
        cwd: &Path,
        env: Option<BTreeMap<String, String>>,
    ) -> Result<Command> {
        require_request!(!command.trim().is_empty(), "command is required");
        let mut cmd = Command::new(&self.settings.shell);
        cmd.arg("-c")
            .arg(command)
            .current_dir(cwd)
            .env_clear()
            .envs(self.environment(env)?);
        // SAFETY: setsid is async-signal-safe and no allocation occurs in the child.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.kill_on_drop(true);
        Ok(cmd)
    }
    pub async fn exec(&self, request: ExecRequest, policy: Policy) -> Result<Value> {
        let runtime = self.clone();
        let (send, receive) = oneshot::channel();
        tokio::task::spawn_blocking(move || runtime.spawn_exec(request, policy, send)).await??;
        receive.await?
    }
    fn spawn_exec(
        &self,
        request: ExecRequest,
        policy: Policy,
        send: oneshot::Sender<Result<Value>>,
    ) -> Result<()> {
        if send.is_closed() {
            return Ok(());
        }
        let meta = self.exec_metadata(&request, &policy)?;
        let mut cmd = self.command(&request.command, &meta.cwd, request.env)?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.spawn_owned_child(cmd, policy, meta, send)
    }

    fn spawn_owned_child(
        &self,
        mut cmd: Command,
        policy: Policy,
        meta: ExecMetadata,
        send: oneshot::Sender<Result<Value>>,
    ) -> Result<()> {
        let slot = self.admission.acquire(policy.max_concurrent_processes)?;
        if send.is_closed() {
            return Ok(());
        }
        let child = cmd.spawn()?;
        let group = ProcessGroup::new(&child)?;
        require_piped_output(&child)?;
        tokio::spawn(
            OwnedExec {
                child,
                group,
                meta,
                _slot: slot,
                send,
            }
            .run(),
        );
        Ok(())
    }

    fn exec_metadata(&self, request: &ExecRequest, policy: &Policy) -> Result<ExecMetadata> {
        let id = project_identifier(&request.workspace_id)?.to_owned();
        let cwd = self.cwd(&id, &request.cwd)?;
        let limit = request
            .max_output_bytes
            .filter(|bytes| *bytes != 0)
            .unwrap_or(self.settings.max_exec_output_bytes)
            .min(self.settings.max_exec_output_bytes);
        let budget = bounded_seconds(request.timeout_seconds, policy.max_exec_timeout_seconds)?;
        Ok(ExecMetadata {
            id,
            command: request.command.clone(),
            cwd,
            limit,
            budget,
        })
    }
}

// The detached supervisor owns the admission slot, process group and
// reply even after an HTTP observer is cancelled. It never abandons a child.
struct ExecMetadata {
    id: String,
    command: String,
    cwd: PathBuf,
    limit: usize,
    budget: Duration,
}

struct OwnedExec {
    child: Child,
    group: ProcessGroup,
    meta: ExecMetadata,
    _slot: Slot,
    send: oneshot::Sender<Result<Value>>,
}

type DrainHandle = tokio::task::JoinHandle<std::io::Result<(Vec<u8>, bool)>>;
type DrainData = (Vec<u8>, bool);

fn require_piped_output(child: &Child) -> Result<()> {
    anyhow::ensure!(child.stdout.is_some(), "missing stdout");
    anyhow::ensure!(child.stderr.is_some(), "missing stderr");
    Ok(())
}

async fn completed_exec_output(
    out: &mut DrainHandle,
    err: &mut DrainHandle,
) -> Result<(DrainData, DrainData)> {
    timeout(Duration::from_secs(2), async {
        tokio::try_join!(
            async { Ok::<_, anyhow::Error>((&mut *out).await??) },
            async { Ok::<_, anyhow::Error>((&mut *err).await??) }
        )
    })
    .await?
}

async fn stop_exec_reader(handle: DrainHandle) {
    if !handle.is_finished() {
        handle.abort();
        let _ = handle.await;
    }
}

struct ExecReceipt {
    status: ExitStatus,
    timed_out: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_truncated: bool,
    stderr_truncated: bool,
    started: chrono::DateTime<Utc>,
    elapsed: f64,
}

impl ExecReceipt {
    fn publish(self, meta: &ExecMetadata) -> Value {
        json!({
            "workspace_id":meta.id, "command":meta.command, "cwd":meta.cwd,
            "exit_code":return_code(self.status), "timed_out":self.timed_out,
            "stdout":String::from_utf8_lossy(&self.stdout),
            "stderr":String::from_utf8_lossy(&self.stderr),
            "stdout_truncated":self.stdout_truncated,
            "stderr_truncated":self.stderr_truncated,
            "started_at":self.started.to_rfc3339_opts(SecondsFormat::Micros, false),
            "ended_at":Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false),
            "duration_seconds":rounded(self.elapsed),
            "timeout_seconds":meta.budget.as_secs_f64(),
        })
    }
}

impl OwnedExec {
    async fn wait_status(&mut self) -> Result<(ExitStatus, bool)> {
        tokio::select! {
            result = timeout(self.meta.budget, self.child.wait()) => match result {
                Ok(status) => Ok((status?, false)),
                Err(_) => Ok((terminate(&mut self.child, &self.group,
                    Duration::from_secs(2)).await?, true)),
            },
            _ = self.send.closed() => {
                terminate(&mut self.child, &self.group, Duration::from_millis(100)).await?;
                anyhow::bail!("terminal request cancelled")
            }
        }
    }

    async fn collect(
        &mut self,
        out: &mut DrainHandle,
        err: &mut DrainHandle,
        started: chrono::DateTime<Utc>,
        clock: Instant,
    ) -> Result<Value> {
        let (status, timed_out) = self.wait_status().await?;
        self.group.finish().await;
        let ((stdout, stdout_truncated), (stderr, stderr_truncated)) =
            completed_exec_output(out, err).await?;
        Ok(ExecReceipt {
            status,
            timed_out,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            started,
            elapsed: clock.elapsed().as_secs_f64(),
        }
        .publish(&self.meta))
    }

    async fn run(mut self) {
        let started = Utc::now();
        let clock = Instant::now();
        let stdout = self.child.stdout.take().expect("validated piped stdout");
        let stderr = self.child.stderr.take().expect("validated piped stderr");
        let mut out = tokio::spawn(drain(stdout, self.meta.limit));
        let mut err = tokio::spawn(drain(stderr, self.meta.limit));
        let result = self.collect(&mut out, &mut err, started, clock).await;
        stop_exec_reader(out).await;
        stop_exec_reader(err).await;
        drop(self.group);
        drop(self._slot);
        let _ = self.send.send(result);
    }
}

#[derive(serde::Deserialize)]
pub struct ExecRequest {
    pub workspace_id: String,
    pub command: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: f64,
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
}
fn default_timeout() -> f64 {
    60.0
}
pub fn bounded_seconds(requested: f64, maximum: u64) -> Result<Duration> {
    require_request!(requested.is_finite(), "timeout must be finite");
    Ok(Duration::from_secs_f64(
        requested.max(0.1).min(maximum as f64),
    ))
}
pub fn rounded(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}
pub fn return_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(1))
}
pub struct ProcessGroup {
    pid: i32,
    armed: std::sync::atomic::AtomicBool,
}
impl ProcessGroup {
    pub fn new(child: &Child) -> Result<Self> {
        let pid = child
            .id()
            .ok_or_else(|| anyhow::anyhow!("missing process id"))?;
        Ok(Self {
            pid: i32::try_from(pid)?,
            armed: std::sync::atomic::AtomicBool::new(true),
        })
    }
    pub fn pid(&self) -> i32 {
        self.pid
    }
    pub fn signal(&self, signal: i32) -> bool {
        if !self.armed.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        // SAFETY: negative pid targets the session started by this child.
        let result = unsafe { libc::kill(-self.pid, signal) };
        if result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            // The group no longer exists. Never send another signal to that
            // numeric ID after observing its disappearance.
            self.armed
                .store(false, std::sync::atomic::Ordering::Release);
            return false;
        }
        // Other failures do not establish that the group is empty.
        true
    }
    pub async fn finish(&self) {
        if self.signal(libc::SIGTERM) {
            // A surviving group retains its bounded TERM grace. There is no
            // unconditional sleep on the ordinary, already-reaped exit path.
            sleep(Duration::from_millis(100)).await;
            self.signal(libc::SIGKILL);
        }
        self.armed
            .store(false, std::sync::atomic::Ordering::Release);
    }
}
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
    }
}
pub async fn terminate(
    child: &mut Child,
    group: &ProcessGroup,
    grace: Duration,
) -> Result<ExitStatus> {
    group.signal(libc::SIGTERM);
    let status = match timeout(grace, child.wait()).await {
        Ok(result) => result?,
        Err(_) => {
            group.signal(libc::SIGKILL);
            timeout(Duration::from_secs(2), child.wait()).await??
        }
    };
    Ok(status)
}
pub async fn drain(
    mut stream: impl AsyncRead + Unpin,
    limit: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buffer = Vec::new();
    let mut truncated = false;
    let mut chunk = [0; 65536];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let copy = n.min(limit.saturating_sub(buffer.len()));
        buffer.extend_from_slice(&chunk[..copy]);
        truncated |= copy != n;
    }
    Ok((buffer, truncated))
}

#[cfg(test)]
mod environment_contract_tests {
    use super::*;

    fn rejects_override(name: &str, value: &str) {
        let mut env = BTreeMap::new();
        let patch = Some(BTreeMap::from([(name.into(), value.into())]));
        assert!(apply_environment_overrides(&mut env, patch).is_err());
        assert!(env.is_empty());
    }

    #[test]
    fn invalid_terminal_environment_overrides_fail_closed() {
        for name in ["", "BAD=NAME", "BAD\0NAME"] {
            rejects_override(name, "value");
        }
        rejects_override("SAFE", "a\0b");
    }

    #[test]
    fn explicit_terminal_environment_wins_over_derived_cache_paths() {
        let mut env = BTreeMap::from([("GRADLE_USER_HOME".into(), "/custom".into())]);
        apply_environment_overrides(
            &mut env,
            Some(BTreeMap::from([("PATH".into(), "/custom/bin".into())])),
        )
        .unwrap();
        configure_gradle_home(&mut env);
        assert_eq!(env["GRADLE_USER_HOME"], "/custom");
        assert_eq!(env["PATH"], "/custom/bin");
    }

    #[test]
    fn temporary_compilation_uses_private_cache_unless_explicitly_overridden() {
        let mut env = BTreeMap::new();
        populate_cache_environment(
            &mut env,
            &Settings::default(),
            Path::new("/workspace"),
            Path::new("/ssd/cache"),
        );
        assert_eq!(env["TMPDIR"], "/ssd/cache/tmp");
        assert_eq!(env["GOTMPDIR"], "/ssd/cache/tmp");
        apply_environment_overrides(
            &mut env,
            Some(BTreeMap::from([("TMPDIR".into(), "/explicit".into())])),
        )
        .unwrap();
        assert_eq!(env["TMPDIR"], "/explicit");
    }

    #[test]
    fn separate_cache_guard_rejects_an_unmounted_ssd() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let settings = Settings {
            cache_root: Some(cache),
            require_separate_cache_fs: true,
            ..Settings::default()
        };
        let error = check_cache_filesystem(&settings, root.path()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cache shares workspace filesystem")
        );
    }
}
