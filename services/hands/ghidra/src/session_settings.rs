//! Persist the existing project-session lifecycle settings without a Python bridge.
use crate::engine::EngineError;
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

const FILE: &str = "project_session_settings.json";
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Settings {
    idle_timeout_seconds: f64,
    #[serde(default)]
    policy: ProjectPolicy,
    #[serde(default)]
    revision: u64,
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectPolicy {
    pub autosave_enabled: bool,
    pub autosave_delay_seconds: u64,
    pub max_open_projects: usize,
}

impl Default for ProjectPolicy {
    fn default() -> Self {
        Self {
            autosave_enabled: false,
            autosave_delay_seconds: 5,
            max_open_projects: 0,
        }
    }
}

impl ProjectPolicy {
    fn validate(self) -> Result<(), EngineError> {
        if !(1..=3600).contains(&self.autosave_delay_seconds) || self.max_open_projects > 64 {
            return Err(EngineError::Invalid("invalid project policy"));
        }
        Ok(())
    }
}
#[derive(Clone)]
pub struct SessionSettings {
    changed: tokio::sync::watch::Sender<()>,
    dir: Arc<Dir>,
    value: Arc<Mutex<(Settings, bool)>>,
}
fn invalid() -> EngineError {
    EngineError::Invalid("idle_timeout_seconds must be finite and between 0 and 86400")
}
fn storage() -> EngineError {
    EngineError::Rejected("Project session settings storage unavailable or invalid".into())
}
fn validate(value: f64) -> Result<(), EngineError> {
    if value.is_finite() && (0.0..=86400.0).contains(&value) {
        Ok(())
    } else {
        Err(invalid())
    }
}
fn session_read_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

fn read_persisted_settings(dir: &Dir) -> Result<Settings, EngineError> {
    let file = dir
        .open_with(FILE, &session_read_options())
        .map_err(|_| storage())?;
    if !file.metadata().map_err(|_| storage())?.is_file() {
        return Err(storage());
    }
    let mut bytes = Vec::new();
    file.take(4097)
        .read_to_end(&mut bytes)
        .map_err(|_| storage())?;
    if bytes.len() > 4096 {
        return Err(storage());
    }
    let value: Settings = serde_json::from_slice(&bytes).map_err(|_| storage())?;
    validate(value.idle_timeout_seconds)?;
    value.policy.validate()?;
    Ok(value)
}

fn load_settings(dir: &Dir, default: f64) -> Result<(Settings, bool), EngineError> {
    match dir.symlink_metadata(FILE) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 4096 => {
            Ok((read_persisted_settings(dir)?, true))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((
            Settings {
                idle_timeout_seconds: default,
                policy: ProjectPolicy::default(),
                revision: 0,
            },
            false,
        )),
        _ => Err(storage()),
    }
}

fn session_write_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn write_session_temp(dir: &Dir, temp: &str, next: &Settings) -> Result<(), EngineError> {
    let mut file = dir
        .open_with(temp, &session_write_options())
        .map_err(|_| storage())?;
    serde_json::to_writer(&mut file, next).map_err(|_| storage())?;
    file.write_all(b"\n").map_err(|_| storage())?;
    file.sync_all().map_err(|_| storage())?;
    dir.rename(temp, dir, FILE).map_err(|_| storage())
}

fn persist_settings(dir: &Dir, next: &Settings) -> Result<(), EngineError> {
    let temp = format!(".session-settings-{}.tmp", Uuid::new_v4());
    let result = write_session_temp(dir, &temp, next);
    if result.is_err() {
        let _ = dir.remove_file(&temp);
    }
    result
}

impl SessionSettings {
    pub fn open(root: &Path, default: f64) -> Result<Self, EngineError> {
        validate(default)?;
        let dir = Dir::open_ambient_dir(root, ambient_authority()).map_err(|_| storage())?;
        let (settings, persisted) = load_settings(&dir, default)?;
        Ok(Self {
            dir: Arc::new(dir),
            changed: tokio::sync::watch::channel(()).0,
            value: Arc::new(Mutex::new((settings, persisted))),
        })
    }

    pub fn changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.changed.subscribe()
    }
    pub fn timeout(&self) -> Result<Duration, EngineError> {
        Ok(Duration::from_secs_f64(
            self.value
                .lock()
                .map_err(|_| storage())?
                .0
                .idle_timeout_seconds,
        ))
    }
    pub fn get(&self) -> Result<Value, EngineError> {
        let guard = self.value.lock().map_err(|_| storage())?;
        Ok(Self::snapshot(*guard))
    }
    fn snapshot(guard: (Settings, bool)) -> Value {
        json!({"idle_timeout_seconds":guard.0.idle_timeout_seconds,
            "revision":guard.0.revision,"policy":guard.0.policy,
            "auto_release_enabled":guard.0.idle_timeout_seconds>0.0,
            "source":if guard.1{"persistent"}else{"environment_default"}})
    }
    pub fn set(&self, value: f64) -> Result<Value, EngineError> {
        self.update(value, None)
    }

    pub fn policy(&self) -> Result<ProjectPolicy, EngineError> {
        Ok(self.value.lock().map_err(|_| storage())?.0.policy)
    }

    pub fn update(
        &self,
        value: f64,
        change: Option<(u64, ProjectPolicy)>,
    ) -> Result<Value, EngineError> {
        validate(value)?;
        let mut guard = self.value.lock().map_err(|_| storage())?;
        let mut next = guard.0;
        if let Some((revision, policy)) = change {
            if revision != next.revision {
                return Err(EngineError::CallerRejected("Project policy changed".into()));
            }
            policy.validate()?;
            next.policy = policy;
        }
        next.revision = next.revision.checked_add(1).ok_or_else(storage)?;
        next.idle_timeout_seconds = value;
        persist_settings(&self.dir, &next)?;
        *guard = (next, true);
        self.changed.send_replace(());
        Ok(Self::snapshot(*guard))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_policy_is_upgraded_and_stale_writes_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join(FILE), r#"{"idle_timeout_seconds":30}"#).unwrap();
        let settings = SessionSettings::open(root, 0.0).unwrap();
        assert_eq!(settings.policy().unwrap(), ProjectPolicy::default());
        let mut policy = ProjectPolicy {
            autosave_enabled: true,
            ..Default::default()
        };
        settings.update(30., Some((0, policy))).unwrap();
        settings.set(20.).unwrap();
        assert!(settings.update(30., Some((1, policy))).is_err());
        let reopened = SessionSettings::open(root, 0.).unwrap();
        assert_eq!(reopened.policy().unwrap(), policy);
        assert_eq!(reopened.get().unwrap()["revision"], 2);
        policy.autosave_delay_seconds = 0;
        assert!(reopened.update(30., Some((2, policy))).is_err());
    }

    #[test]
    fn settings_are_persisted_without_changing_default_semantics() {
        let temp = tempfile::tempdir().unwrap();
        let settings = SessionSettings::open(temp.path(), 60.0).unwrap();
        assert_eq!(settings.get().unwrap()["source"], "environment_default");
        settings.set(0.0).unwrap();
        let reopened = SessionSettings::open(temp.path(), 120.0).unwrap();
        assert_eq!(reopened.get().unwrap()["source"], "persistent");
        assert_eq!(reopened.get().unwrap()["idle_timeout_seconds"], 0.0);
    }

    #[cfg(unix)]
    #[test]
    fn persisted_settings_symlink_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside.json");
        std::fs::write(&outside, "{\"idle_timeout_seconds\":30}").unwrap();
        std::os::unix::fs::symlink(outside, temp.path().join(FILE)).unwrap();
        assert!(SessionSettings::open(temp.path(), 60.0).is_err());
    }
}
