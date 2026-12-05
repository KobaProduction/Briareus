//! Browser-scoped CDP downloads. Both operator clicks and MCP clicks use
//! the same completion store, and a GUID is published at most once.
use crate::{
    cdp::{Cdp, CdpError, Event},
    files::{FileError, Workspace, download_filename},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::{Mutex, Notify, broadcast},
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;

const MAX_PENDING: usize = 256;
const MAX_COMPLETED: usize = 256;
#[derive(Debug, Error)]
pub enum DownloadError {
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error(transparent)]
    File(#[from] FileError),
    #[error("browser download completion was not observed")]
    Timeout,
    #[error("browser download was interrupted or could not be saved")]
    Failed,
    #[error("browser download event stream lost events")]
    Lost,
    #[error("browser download transfer path is invalid")]
    Path,
}
type Result<T> = std::result::Result<T, DownloadError>;
#[derive(Clone, Debug)]
struct Pending {
    filename: String,
}
#[derive(Clone, Debug)]
pub struct Completed {
    pub info: Value,
    pub suggested_filename: String,
}
#[derive(Clone)]
enum Outcome {
    Saved(Completed),
    Failed,
}
#[derive(Default)]
struct State {
    pending: BTreeMap<String, Pending>,
    completed: BTreeMap<String, Outcome>,
    order: VecDeque<String>,
    lost: bool,
}
#[derive(Clone)]
pub struct Downloads {
    workspace: Workspace,
    transfer: PathBuf,
    state: Arc<Mutex<State>>,
    notify: Arc<Notify>,
}
pub struct DownloadWorker {
    pub client: Cdp,
    pub cancel: CancellationToken,
    pub task: tokio::task::JoinHandle<()>,
    pub store: Downloads,
}
impl Downloads {
    pub fn new(workspace: Workspace, transfer_root: &Path) -> Result<Self> {
        // Use the existing shared Chromium/Hand transfer volume, not the
        // profile, workspace state or a second persistent volume.
        let root = transfer_root
            .canonicalize()
            .map_err(|_| DownloadError::Path)?;
        if !root.is_dir() || root == Path::new("/") || root.starts_with(workspace.root()) {
            return Err(DownloadError::Path);
        }
        let transfer = root.join(format!(
            "native-downloads-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir(&transfer).map_err(|_| DownloadError::Path)?;
        Ok(Self {
            workspace,
            transfer,
            state: Arc::new(Mutex::new(State::default())),
            notify: Arc::new(Notify::new()),
        })
    }
    pub async fn start(self, client: Cdp, timeout: Duration) -> Result<DownloadWorker> {
        let events = client.download_events();
        // Chromium writes a completed GUID, not a caller-controlled filename.
        // Our publisher then chooses a collision-safe workspace filename.
        client
            .call(
                "Browser.setDownloadBehavior",
                json!({
                    "behavior":"allowAndName","downloadPath":self.transfer,"eventsEnabled":true
                }),
                timeout,
            )
            .await?;
        let cancel = CancellationToken::new();
        let task = tokio::spawn(self.clone().run(client.clone(), events, cancel.clone()));
        Ok(DownloadWorker {
            client,
            cancel,
            task,
            store: self,
        })
    }
    async fn remember(&self, guid: String, outcome: Outcome) {
        let mut state = self.state.lock().await;
        if state.completed.contains_key(&guid) {
            return;
        }
        state.order.push_back(guid.clone());
        state.completed.insert(guid, outcome);
        while state.order.len() > MAX_COMPLETED {
            if let Some(old) = state.order.pop_front() {
                state.completed.remove(&old);
            }
        }
        drop(state);
        self.notify.notify_waiters();
    }
    async fn run(
        self,
        client: Cdp,
        mut events: broadcast::Receiver<Event>,
        cancel: CancellationToken,
    ) {
        loop {
            tokio::select! {
                _=cancel.cancelled()=>break,
                _=client.closed()=>break,
                event=events.recv()=> match event{
                    Ok(event)=>self.process(event).await,
                    Err(_)=>{
                        self.state.lock().await.lost=true;
                        self.notify.notify_waiters();
                        break;
                    }
                }
            }
        }
        let mut state = self.state.lock().await;
        state.lost = true;
        drop(state);
        self.notify.notify_waiters();
        // Remove only a confirmed empty directory created by this worker.
        // An interrupted download remains available to the operator.
        let _ = std::fs::remove_dir(&self.transfer);
    }
    async fn process(&self, event: Event) {
        if event.session_id.is_some() {
            return;
        }
        let p = &*event.params;
        let Some(guid) = p["guid"].as_str().filter(|v| valid_guid(v)) else {
            return;
        };
        match event.method.as_str() {
            "Browser.downloadWillBegin" => {
                let (Some(filename), Some(frame_id)) =
                    (p["suggestedFilename"].as_str(), p["frameId"].as_str())
                else {
                    return;
                };
                if filename.len() > 4096 || frame_id.len() > 128 {
                    return;
                }
                let mut state = self.state.lock().await;
                if state.completed.contains_key(guid) || state.pending.contains_key(guid) {
                    return;
                }
                if state.pending.len() >= MAX_PENDING {
                    state.lost = true;
                    self.notify.notify_waiters();
                    return;
                }
                state.pending.insert(
                    guid.into(),
                    Pending {
                        filename: filename.into(),
                    },
                );
            }
            "Browser.downloadProgress" => {
                let terminal = matches!(p["state"].as_str(), Some("completed" | "canceled"));
                if !terminal {
                    return;
                }
                let pending = self.state.lock().await.pending.remove(guid);
                let Some(pending) = pending else {
                    return;
                };
                let outcome = if p["state"] == "completed" {
                    let store = self.workspace.clone();
                    let source = self.transfer.join(guid);
                    let filename = pending.filename;
                    match tokio::task::spawn_blocking(move || {
                        publish_completed(&store, &source, &filename)
                    })
                    .await
                    {
                        Ok(Ok(value)) => Outcome::Saved(value),
                        _ => Outcome::Failed,
                    }
                } else {
                    Outcome::Failed
                };
                self.remember(guid.into(), outcome).await;
            }
            _ => {}
        }
    }
    /// Subscribe before dispatching a click. A browser-wide event must belong
    /// to a frame of the selected page, and the same GUID is then awaited in
    /// the passive completion store (never save the file twice).
    pub async fn wait_begin(
        &self,
        events: &mut broadcast::Receiver<Event>,
        frames: &[String],
        until: Instant,
    ) -> Result<String> {
        loop {
            let event = timeout_at(until, events.recv())
                .await
                .map_err(|_| DownloadError::Timeout)?
                .map_err(|_| DownloadError::Lost)?;
            if event.session_id.is_some() || event.method != "Browser.downloadWillBegin" {
                continue;
            }
            let p = &*event.params;
            if !frames.iter().any(|f| p["frameId"] == *f) {
                continue;
            }
            let guid = p["guid"]
                .as_str()
                .filter(|v| valid_guid(v))
                .ok_or(DownloadError::Failed)?;
            return Ok(guid.into());
        }
    }
    pub async fn completed(&self, guid: &str, until: Instant) -> Result<Completed> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let state = self.state.lock().await;
                if let Some(outcome) = state.completed.get(guid) {
                    return match outcome {
                        Outcome::Saved(value) => Ok(value.clone()),
                        Outcome::Failed => Err(DownloadError::Failed),
                    };
                }
                if state.lost {
                    return Err(DownloadError::Lost);
                }
            }
            timeout_at(until, notified)
                .await
                .map_err(|_| DownloadError::Timeout)?;
        }
    }
}
fn valid_guid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn publish_completed(workspace: &Workspace, source: &Path, filename: &str) -> Result<Completed> {
    let safe = download_filename(filename);
    let mut name = safe.clone();
    for _ in 0..32 {
        let destination = format!("browser/downloads/{name}");
        match workspace.copy_completed(source, &destination, false) {
            Ok(info) => {
                std::fs::remove_file(source).map_err(|_| DownloadError::Failed)?;
                return Ok(Completed {
                    info,
                    suggested_filename: filename.into(),
                });
            }
            Err(FileError::Exists) => {
                let path = Path::new(&safe);
                let stem = path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .unwrap_or("download");
                let extension = path
                    .extension()
                    .and_then(|v| v.to_str())
                    .map(|v| format!(".{v}"))
                    .unwrap_or_default();
                name = format!(
                    "{stem}-{}{}",
                    &uuid::Uuid::new_v4().simple().to_string()[..10],
                    extension
                );
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(DownloadError::Failed)
}
impl DownloadWorker {
    pub async fn stop(self) {
        // Restore Chromium's profile-owned download behavior before the
        // Hand disconnects; never leave an empty removed transfer path active.
        if self.client.alive() {
            let _ = self
                .client
                .call(
                    "Browser.setDownloadBehavior",
                    json!({"behavior":"default","eventsEnabled":false}),
                    Duration::from_secs(3),
                )
                .await;
        }
        self.cancel.cancel();
        let _ = self.task.await;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completed_publication_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        std::fs::create_dir(&root).unwrap();
        let workspace = Workspace::new(&root).unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, b"first").unwrap();
        std::fs::write(&b, b"second").unwrap();
        let one = publish_completed(&workspace, &a, "../same.txt").unwrap();
        let two = publish_completed(&workspace, &b, "same.txt").unwrap();
        assert_eq!(one.info["path"], "browser/downloads/same.txt");
        assert_ne!(one.info["path"], two.info["path"]);
        assert_eq!(
            std::fs::read(root.join(one.info["path"].as_str().unwrap())).unwrap(),
            b"first"
        );
        assert!(!a.exists() && !b.exists());
    }
}
