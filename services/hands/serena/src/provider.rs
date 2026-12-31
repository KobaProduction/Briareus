//! Private, same-UID Unix socket transport to the independently deployed
//! Serena provider. The Hand owns no Python child or language-server process.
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
    let metadata = std::fs::symlink_metadata(path).context("Serena provider socket unavailable")?;
    ensure!(
        metadata.file_type().is_socket()
            // SAFETY: geteuid has no pointer arguments or side effects.
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600,
        "untrusted Serena provider socket"
    );
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(path)).await??;
    ensure!(
        stream.peer_cred()?.uid() == metadata.uid(),
        "unexpected Serena provider peer"
    );
    Ok(stream)
}

async fn read_ack(stream: &mut UnixStream) -> Result<Ack> {
    let mut bytes = Vec::new();
    loop {
        let byte = stream.read_u8().await?;
        if byte == b'\n' {
            break;
        }
        ensure!(bytes.len() < 1024, "Serena provider response too large");
        bytes.push(byte);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn ack_rejection(reason: Option<&str>) -> Option<&'static str> {
    match reason {
        Some("tools_unprovisioned") => {
            Some("Shared Serena tools are not provisioned; ask the operator")
        }
        Some("tools_unprotected") => Some("Shared toolchains must be operator-owned and read-only"),
        Some("invalid_folder") => {
            Some("Project folder must be an existing directory inside Server workspace")
        }
        Some("busy") => {
            Some("Serena provider project session is busy; no operation was dispatched")
        }
        Some("invalid_project") => Some("invalid project_id or project folder"),
        _ => None,
    }
}

fn validate_ack(ack: Ack) -> Result<Ack> {
    if ack.ok && ack.reason.is_none() {
        return Ok(ack);
    }
    if let Some(message) = ack_rejection(ack.reason.as_deref()) {
        return Err(Rejected(message).into());
    }
    anyhow::bail!("Serena provider request failed")
}

async fn handshake(stream: &mut UnixStream, request: Value, deadline: Duration) -> Result<Ack> {
    let mut payload = serde_json::to_vec(&request)?;
    ensure!(
        payload.len() < MAX_HEADER,
        "Serena provider request too large"
    );
    payload.push(b'\n');
    let ack = tokio::time::timeout(deadline, async {
        stream.write_all(&payload).await?;
        read_ack(stream).await
    })
    .await??;
    validate_ack(ack)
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
    let value = ack.instance.context("missing provider instance")?;
    ensure!(
        value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid provider instance"
    );
    Ok(value)
}

pub async fn health(settings: &Settings) -> Result<String> {
    let mut stream = connect(&settings.state.join(SOCKET_NAME)).await?;
    instance(handshake(&mut stream, json!({"v":1,"op":"health"}), CONNECT_TIMEOUT).await?)
}

async fn start_provider_session(
    socket: &Path,
    session: &str,
    project: Option<&Project>,
) -> Result<(String, UnixStream)> {
    let mut stream = connect(socket).await?;
    let ack = handshake(
        &mut stream,
        json!({"v":1,"op":"start","session":session,"project":project}),
        Duration::from_secs(15),
    )
    .await?;
    Ok((instance(ack)?, stream))
}

async fn initialize_client(
    stream: UnixStream,
    socket: &Path,
    session: &str,
) -> Result<RunningService<RoleClient, ()>> {
    let (reader, writer) = stream.into_split();
    match tokio::time::timeout(Duration::from_secs(60), ().serve((reader, writer))).await {
        Ok(Ok(client)) => Ok(client),
        _ => {
            wait_closed(socket, session).await?;
            anyhow::bail!("Serena provider initialization failed or timed out")
        }
    }
}

pub struct Provider {
    socket: PathBuf,
    session: String,
    instance: String,
    client: Option<RunningService<RoleClient, ()>>,
}
impl Provider {
    pub async fn start(settings: &Settings, project: Option<&Project>) -> Result<Self> {
        let socket = settings.state.join(SOCKET_NAME);
        let session = uuid::Uuid::new_v4().simple().to_string();
        let (instance, stream) = start_provider_session(&socket, &session, project).await?;
        let client = initialize_client(stream, &socket, &session).await?;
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
        self.client.as_ref().expect("active provider session")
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
        // Confirm that the provider has actually terminated the child group.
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
