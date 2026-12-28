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
        Ok(json!({"idle_timeout_seconds":guard.0.idle_timeout_seconds,
            "auto_release_enabled":guard.0.idle_timeout_seconds>0.0,
            "source":if guard.1{"persistent"}else{"environment_default"}}))
    }
    pub fn set(&self, value: f64) -> Result<Value, EngineError> {
        validate(value)?;
        let mut guard = self.value.lock().map_err(|_| storage())?;
        let next = Settings {
            idle_timeout_seconds: value,
        };
        persist_settings(&self.dir, &next)?;
        *guard = (next, true);
        drop(guard);
        self.changed.send_replace(());
        self.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
