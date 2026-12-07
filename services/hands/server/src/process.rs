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
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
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
impl ProcessRuntime {
    pub fn new(workspace: Workspace, settings: Settings) -> Result<Self> {
        std::fs::create_dir_all(workspace.resolve("projects", false)?)?;
        std::fs::create_dir_all(&settings.home)?;
        if let Some(cache) = &settings.cache_root {
            std::fs::create_dir_all(cache)?;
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
        let mut env = BTreeMap::from([
            (
                "HOME".into(),
                self.settings.home.to_string_lossy().into_owned(),
            ),
            ("PATH".into(), self.settings.path.clone()),
            ("LANG".into(), self.settings.lang.clone()),
            ("TERM".into(), self.settings.term.clone()),
        ]);
        if let Some(root) = &self.settings.cache_root {
            env.insert(
                "BRIAREUS_SERVER_WORKSPACE".into(),
                self.workspace.root().to_string_lossy().into_owned(),
            );
            env.insert(
                "BRIAREUS_SERVER_CACHE_ROOT".into(),
                root.to_string_lossy().into_owned(),
            );
            env.insert(
                "TERMINAL_BUILD_CACHE_RETENTION_HOURS".into(),
                self.settings.build_cache_retention.hours.to_string(),
            );
            env.insert(
                "TERMINAL_BUILD_CACHE_CLEANUP_BATCH_SIZE".into(),
                self.settings.build_cache_retention.batch.to_string(),
            );
            env.insert(
                "TERMINAL_BUILD_CACHE_SOFT_FREE_GIB".into(),
                self.settings
                    .build_cache_retention
                    .soft_free_gib
                    .to_string(),
            );
            env.insert(
                "TERMINAL_SCCACHE_ENABLED".into(),
                if self.settings.sccache_enabled {
                    "true"
                } else {
                    "false"
                }
                .into(),
            );
            env.insert(
                "TERMINAL_SCCACHE_CACHE_SIZE_GIB".into(),
                self.settings.sccache_cache_size_gib.to_string(),
            );
            for (key, name) in [
                ("UV_CACHE_DIR", "uv"),
                ("PIP_CACHE_DIR", "pip"),
                ("BUN_INSTALL_CACHE_DIR", "bun"),
                ("npm_config_cache", "npm"),
                ("GOCACHE", "go-build"),
                ("GOMODCACHE", "go-mod"),
                ("CCACHE_DIR", "ccache"),
                ("SCCACHE_DIR", "sccache"),
                ("PLATFORMIO_CACHE_DIR", "platformio"),
            ] {
                env.insert(key.into(), root.join(name).to_string_lossy().into_owned());
            }
        }
        for (name, key) in [
            ("packages", "PLATFORMIO_PACKAGES_DIR"),
            ("platforms", "PLATFORMIO_PLATFORMS_DIR"),
        ] {
            let path = self
                .workspace
                .root()
                .join("toolchains/platformio")
                .join(name);
            if path.is_dir() {
                env.insert(key.into(), path.to_string_lossy().into_owned());
            }
        }
        for (key, value) in overrides.unwrap_or_default() {
            require_request!(
                !key.is_empty() && !key.contains(['=', '\0']),
                "invalid environment variable name"
            );
            require_request!(!value.contains('\0'), "invalid environment value for {key}");
            env.insert(key, value);
        }
        if let Some(cache) = &self.settings.cache_root {
            let config_root = env.get("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| {
                env.get("HOME")
                    .map(|home| PathBuf::from(home).join(".config"))
            });
            let custom = env.keys().any(|key| {
                key.starts_with("SCCACHE_")
                    && !matches!(key.as_str(), "SCCACHE_DIR" | "SCCACHE_CACHE_SIZE")
            }) || config_root.is_some_and(|path| path.join("sccache/config").exists());
            if env
                .get("TERMINAL_SCCACHE_ENABLED")
                .is_some_and(|v| v == "true")
                && env
                    .get("SCCACHE_DIR")
                    .is_some_and(|v| Path::new(v) == cache.join("sccache"))
                && !custom
            {
                env.insert("BRIAREUS_SERVER_SCCACHE_MANAGED".into(), "1".into());
                env.insert(
                    "SCCACHE_SERVER_UDS".into(),
                    cache.join(".sccache.sock").to_string_lossy().into_owned(),
                );
                env.insert("SCCACHE_CONF".into(), "/dev/null".into());
                env.insert("SCCACHE_CLIENT_SIDE".into(), "1".into());
                env.insert("SCCACHE_ALLOW_INCREMENTAL".into(), "1".into());
                env.insert("SCCACHE_IGNORE_SERVER_IO_ERROR".into(), "1".into());
                env.entry("SCCACHE_CACHE_SIZE".into())
                    .or_insert_with(|| format!("{}G", self.settings.sccache_cache_size_gib));
            }
        }
        if self.settings.cache_root.is_some() {
            // Gradle Wrapper bypasses PATH. Native environment defaults
            // are therefore the authority for both gradle and ./gradlew.
            if let Some(home) = env.get("HOME") {
                let gradle_home = PathBuf::from(home).join(".gradle");
                env.entry("GRADLE_USER_HOME".into())
                    .or_insert_with(|| gradle_home.to_string_lossy().into_owned());
            }
            let toolchains = self.workspace.root().join("toolchains");
            let java = toolchains.join("jdk21");
            if executable(&java.join("bin/java")) && executable(&java.join("bin/javac")) {
                env.entry("JAVA_HOME".into())
                    .or_insert_with(|| java.to_string_lossy().into_owned());
            }
            if !env.contains_key("ANDROID_HOME") && !env.contains_key("ANDROID_SDK_ROOT") {
                for sdk in [toolchains.join("android-sdk"), toolchains.join("android")] {
                    if executable(&sdk.join("platform-tools/adb")) && sdk.join("platforms").is_dir()
                    {
                        env.insert("ANDROID_HOME".into(), sdk.to_string_lossy().into_owned());
                        break;
                    }
                }
            }
            // Native CMake initializes these variables only on first
            // configuration. Explicit -D, presets/toolchain variables and
            // per-command env (including empty disable) retain precedence.
            if env.get("PATH").is_some_and(|path| {
                std::env::split_paths(path)
                    .any(|p| p.is_absolute() && executable(&p.join("ccache")))
            }) {
                for key in ["CMAKE_C_COMPILER_LAUNCHER", "CMAKE_CXX_COMPILER_LAUNCHER"] {
                    env.entry(key.into()).or_insert_with(|| "ccache".into());
                }
            }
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
        mut send: oneshot::Sender<Result<Value>>,
    ) -> Result<()> {
        if send.is_closed() {
            return Ok(());
        }
        let id = project_identifier(&request.workspace_id)?.to_owned();
        let cwd = self.cwd(&id, &request.cwd)?;
        let limit = request
            .max_output_bytes
            .filter(|v| *v != 0)
            .unwrap_or(self.settings.max_exec_output_bytes)
            .min(self.settings.max_exec_output_bytes);
        let budget = bounded_seconds(request.timeout_seconds, policy.max_exec_timeout_seconds)?;
        let mut cmd = self.command(&request.command, &cwd, request.env)?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let slot = self.admission.acquire(policy.max_concurrent_processes)?;
        if send.is_closed() {
            return Ok(());
        }
        let mut child = cmd.spawn()?;
        let group = ProcessGroup::new(&child)?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing stderr"))?;
        // Keep cleanup and admission ownership in the supervisor even if
        // the HTTP request is cancelled while waiting on its response.
        tokio::spawn(async move {
            let _slot = slot;
            let started = Utc::now();
            let clock = Instant::now();
            let mut out = tokio::spawn(drain(stdout, limit));
            let mut err = tokio::spawn(drain(stderr, limit));
            let result: Result<Value> = async {
                let (status, timed_out) = tokio::select! {
                    result = timeout(budget, child.wait()) => {
                        match result {
                            Ok(status) => (status?, false),
                            Err(_) => (terminate(&mut child, &group, Duration::from_secs(2)).await?, true)
                        }
                    }
                    _ = send.closed() => {
                        terminate(&mut child, &group, Duration::from_millis(100)).await?;
                        anyhow::bail!("terminal request cancelled");
                    }
                };
                group.finish().await;
                let ((stdout, stdout_truncated), (stderr, stderr_truncated)) =
                    timeout(Duration::from_secs(2), async {
                        tokio::try_join!(
                            async { Ok::<_, anyhow::Error>((&mut out).await??) },
                            async { Ok::<_, anyhow::Error>((&mut err).await??) }
                        )
                    }).await??;
                Ok(json!({
                    "workspace_id":id, "command":request.command, "cwd":cwd,
                    "exit_code":return_code(status), "timed_out":timed_out,
                    "stdout":String::from_utf8_lossy(&stdout), "stderr":String::from_utf8_lossy(&stderr),
                    "stdout_truncated":stdout_truncated, "stderr_truncated":stderr_truncated,
                    "started_at":started.to_rfc3339_opts(SecondsFormat::Micros, false),
                    "ended_at":Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false),
                    "duration_seconds":rounded(clock.elapsed().as_secs_f64()),
                    "timeout_seconds":budget.as_secs_f64()
                }))
            }.await;
            // Do not leak readers on cancellation or exceptional exit.
            if !out.is_finished() {
                out.abort();
                let _ = out.await;
            }
            if !err.is_finished() {
                err.abort();
                let _ = err.await;
            }
            drop(group);
            drop(_slot);
            let _ = send.send(result);
        });
        Ok(())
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
