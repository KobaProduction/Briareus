//! Native stdio MCP session. The upstream Python Serena distribution stays external.
use crate::config::{Project, Rejected, Settings};
use anyhow::{Context, Result, ensure};
use rmcp::{RoleClient, ServiceExt, service::RunningService};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::{Child, Command};

pub struct Engine {
    group: ProcessGroup,
    child: Child,
    client: RunningService<RoleClient, ()>,
    usable: bool,
}
fn operator_config(workspace: &Path, home: &Path, required: bool) -> Result<bool> {
    let source = workspace.join("toolchains/serena/serena_config.yml");
    if !source.is_file() {
        ensure!(
            !required,
            Rejected("Shared Serena tools are not provisioned; ask the operator")
        );
        return Ok(false);
    }
    let root = fs::metadata(workspace)?;
    ensure!(
        root.uid() == 0 && root.mode() & 0o1000 != 0,
        Rejected("Server workspace must have root ownership and a sticky bit")
    );
    for path in [
        workspace.join("toolchains"),
        workspace.join("toolchains/bin"),
        workspace.join("toolchains/serena"),
        source.clone(),
    ] {
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            !metadata.file_type().is_symlink()
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0,
            Rejected("Shared toolchains must be operator-owned and read-only")
        );
    }
    let target = home.join("serena_config.yml");
    // Replace instead of following a pre-existing symlink in the private HOME.
    let temporary = home.join(format!(".config-{}", uuid::Uuid::new_v4()));
    fs::copy(source, &temporary)?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
    fs::rename(temporary, target)?;
    Ok(true)
}
impl Engine {
    pub async fn start(settings: &Settings, project: Option<&Project>) -> Result<Self> {
        let home = settings
            .state
            .join(project.map_or(".catalog", |p| p.project_id.as_str()));
        fs::create_dir_all(&home)?;
        ensure!(
            !fs::symlink_metadata(&home)?.file_type().is_symlink()
                && home.canonicalize()?.starts_with(&settings.state),
            "invalid private Serena home"
        );
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        let provisioned = operator_config(&settings.workspace, &home, project.is_some())?;
        let mut path = Vec::new();
        if provisioned {
            path.push(settings.workspace.join("toolchains/bin"));
        }
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
        ));
        let mut command = Command::new(&settings.command);
        command
            .args([
                "start-mcp-server",
                "--transport",
                "stdio",
                "--context",
                "desktop-app",
                "--agent-interface",
                "tools",
                "--enable-web-dashboard",
                "false",
            ])
            .current_dir(&settings.workspace)
            .env_clear()
            .env("PATH", std::env::join_paths(path)?)
            .env("HOME", &home)
            .env("SERENA_HOME", &home)
            .env("SERENA_DOCKER", "1")
            .env("GOTOOLCHAIN", "local")
            .env("LANG", "C.UTF-8")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONUNBUFFERED", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        if let Some(project) = project {
            command.arg("--project").arg(&project.folder);
        }
        let mut child = command.spawn().context("cannot start Serena child")?;
        let mut group = ProcessGroup(child.id().context("missing Serena child id")? as i32);
        let stdout = child.stdout.take().context("missing child stdout")?;
        let stdin = child.stdin.take().context("missing child stdin")?;
        // A failed initialize must not leave the child or its LSP descendants alive.
        let initialized =
            tokio::time::timeout(Duration::from_secs(60), ().serve((stdout, stdin))).await;
        let client = match initialized {
            Ok(Ok(client)) => client,
            _ => {
                group.kill()?;
                child.wait().await?;
                group.0 = 0;
                anyhow::bail!("Serena child initialization failed or timed out")
            }
        };
        Ok(Self {
            child,
            client,
            group,
            usable: true,
        })
    }
    pub fn client(&self) -> &RunningService<RoleClient, ()> {
        &self.client
    }
    pub fn usable(&self) -> bool {
        self.usable && !self.client.is_closed()
    }
    pub async fn stop(&mut self) -> Result<()> {
        self.usable = false;
        // The group guard survives interruption of the MCP handshake or close.
        let _ = self.client.close_with_timeout(Duration::from_secs(3)).await;
        self.group.kill()?;
        tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await??;
        self.group.0 = 0;
        Ok(())
    }
}
struct ProcessGroup(i32);
impl ProcessGroup {
    fn kill(&self) -> Result<()> {
        if self.0 <= 0 {
            return Ok(());
        }
        // SAFETY: group was obtained from our own child created with process_group(0).
        if unsafe { libc::kill(-self.0, libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error.into());
            }
        }
        Ok(())
    }
}
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}
pub fn resolve_folder(workspace: &Path, folder: &Path) -> Result<PathBuf> {
    ensure!(
        !folder.as_os_str().is_empty(),
        Rejected("project folder is required")
    );
    let path = workspace.join(folder).canonicalize().map_err(|_| {
        Rejected("Project folder must be an existing directory inside Server workspace")
    })?;
    ensure!(
        path.starts_with(workspace) && path.is_dir(),
        Rejected("Project folder must be an existing directory inside Server workspace")
    );
    Ok(path)
}
