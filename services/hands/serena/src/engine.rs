//! Private, same-UID Unix socket transport to the independently deployed
//! Serena engine. The Hand owns no Python child or language-server process.
use crate::config::{Project, Rejected, Settings};
use anyhow::{Context, Result, ensure};
use rmcp::{RoleClient, ServiceExt, service::RunningService};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

const SOCKET_NAME: &str = ".engine.sock";
const MAX_HEADER: usize = 8192;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ack {
    ok: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    instance: Option<String>,
}

async fn connect(path: &Path) -> Result<UnixStream> {
    let metadata = std::fs::symlink_metadata(path).context("Serena engine socket unavailable")?;
    ensure!(
        metadata.file_type().is_socket()
            // SAFETY: geteuid has no pointer arguments or side effects.
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600,
        "untrusted Serena engine socket"
    );
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(path)).await??;
    ensure!(
        stream.peer_cred()?.uid() == metadata.uid(),
        "unexpected Serena engine peer"
    );
    Ok(stream)
}

async fn handshake(stream: &mut UnixStream, request: Value, deadline: Duration) -> Result<Ack> {
    let mut payload = serde_json::to_vec(&request)?;
    ensure!(
        payload.len() < MAX_HEADER,
        "Serena engine request too large"
    );
    payload.push(b'\n');
    let ack: Ack = tokio::time::timeout(deadline, async {
        stream.write_all(&payload).await?;
        // Do not prefetch the first upstream MCP frame while consuming the
        // small transport header.
        let mut bytes = Vec::new();
        loop {
            let byte = stream.read_u8().await?;
            if byte == b'\n' {
                break;
            }
            ensure!(bytes.len() < 1024, "Serena engine response too large");
            bytes.push(byte);
        }
        Ok::<Ack, anyhow::Error>(serde_json::from_slice(&bytes)?)
    })
    .await??;
    if ack.ok && ack.reason.is_none() {
        return Ok(ack);
    }
    let rejection = match ack.reason.as_deref() {
        Some("tools_unprovisioned") => {
            Some("Shared Serena tools are not provisioned; ask the operator")
        }
        Some("tools_unprotected") => Some("Shared toolchains must be operator-owned and read-only"),
        Some("invalid_folder") => {
            Some("Project folder must be an existing directory inside Server workspace")
        }
        Some("busy") => Some("Serena engine project session is busy; no operation was dispatched"),
        Some("invalid_project") => Some("invalid project_id or project folder"),
        _ => None,
    };
    if let Some(message) = rejection {
        return Err(Rejected(message).into());
    }
    anyhow::bail!("Serena engine request failed")
}

async fn wait_closed(path: &Path, session: &str) -> Result<()> {
    let mut stream = connect(path).await?;
    handshake(
        &mut stream,
        json!({"v":1,"op":"wait","session":session}),
        Duration::from_secs(12),
    )
    .await
    .map(|_| ())
}

fn instance(ack: Ack) -> Result<String> {
    let value = ack.instance.context("missing engine instance")?;
    ensure!(
        value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid engine instance"
    );
    Ok(value)
}

pub async fn health(settings: &Settings) -> Result<String> {
    let mut stream = connect(&settings.state.join(SOCKET_NAME)).await?;
    instance(handshake(&mut stream, json!({"v":1,"op":"health"}), CONNECT_TIMEOUT).await?)
}

pub struct Engine {
    socket: PathBuf,
    session: String,
    instance: String,
    client: Option<RunningService<RoleClient, ()>>,
}
impl Engine {
    pub async fn start(settings: &Settings, project: Option<&Project>) -> Result<Self> {
        let socket = settings.state.join(SOCKET_NAME);
        let session = uuid::Uuid::new_v4().simple().to_string();
        let mut stream = connect(&socket).await?;
        let instance = instance(
            handshake(
                &mut stream,
                json!({"v":1,"op":"start","session":session,"project":project}),
                Duration::from_secs(15),
            )
            .await?,
        )?;
        let (reader, writer) = stream.into_split();
        let initialized =
            tokio::time::timeout(Duration::from_secs(60), ().serve((reader, writer))).await;
        let client = match initialized {
            Ok(Ok(client)) => client,
            _ => {
                wait_closed(&socket, &session).await?;
                anyhow::bail!("Serena engine initialization failed or timed out")
            }
        };
        Ok(Self {
            socket,
            session,
            instance,
            client: Some(client),
        })
    }
    pub fn instance(&self) -> &str {
        &self.instance
    }
    pub fn client(&self) -> &RunningService<RoleClient, ()> {
        self.client.as_ref().expect("active engine session")
    }
    pub fn usable(&self) -> bool {
        self.client
            .as_ref()
            .is_some_and(|client| !client.is_closed())
    }
    pub async fn stop(&mut self) -> Result<()> {
        if let Some(mut client) = self.client.take() {
            let _ = client.close_with_timeout(Duration::from_secs(3)).await;
        }
        // Confirm that the engine has actually terminated the child group.
        // Retain the session identity on failure and never replay a tool call.
        wait_closed(&self.socket, &self.session).await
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
