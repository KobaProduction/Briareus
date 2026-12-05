//! Durable per-worker dispatch fence for the direct Java HTTP transport.
//! A PID observation alone is not proof that an outstanding request never
//! reached a replacement process. Clear an unresolved marker only after an
//! explicit supervisor operation and confirmed idle readback.
use crate::{
    engine::{Engine, EngineError},
    supervisor::{Command, Supervisor},
};
use cap_std::fs::{Dir, OpenOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Pending {
    Http {
        method: String,
        path: String,
        pid: u32,
    },
    Control {
        action: String,
        heap: Option<u32>,
        before: Option<u32>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    origin: String,
    worker_index: usize,
    pending: Pending,
}

struct Inner {
    pending: Option<Pending>,
    // Expected live process while this router owns the worker.
    pid: Option<u32>,
    // Set on any failed durable write. Never dispatch again in that process.
    failed: bool,
}

pub(crate) struct WorkerFence {
    supervisor: Supervisor,
    dir: Dir,
    index: usize,
    origin: String,
    _lock: std::fs::File,
    inner: Mutex<Inner>,
}

fn error() -> EngineError {
    EngineError::Rejected("Native worker operation journal unavailable or invalid".into())
}

fn sync(dir: &Dir) -> Result<(), EngineError> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, fsync, openat};
        let fd = openat(
            dir,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| error())?;
        fsync(&fd).map_err(|_| error())
    }
    #[cfg(not(unix))]
    Err(EngineError::Configuration)
}

impl WorkerFence {
    pub(crate) fn open(
        supervisor: Supervisor,
        index: usize,
        origin: &str,
    ) -> Result<Arc<Self>, EngineError> {
        let dir = supervisor.directory()?;
        let name = format!("analyzer-worker-{index}.lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let lock = dir.open_with(&name, &options).map_err(|_| error())?;
        if !lock.metadata().map_err(|_| error())?.is_file() {
            return Err(error());
        }
        let lock = lock.into_std();
        #[cfg(unix)]
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
            |_| {
                EngineError::Rejected(
                    "Another Ghidra router owns this native worker journal".into(),
                )
            },
        )?;
        #[cfg(not(unix))]
        return Err(EngineError::Configuration);
        let name = format!("analyzer-worker-{index}.json");
        let pending = match dir.symlink_metadata(&name) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 4096 => {
                let mut options = OpenOptions::new();
                options.read(true);
                #[cfg(unix)]
                {
                    use cap_std::fs::OpenOptionsExt;
                    options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
                }
                let file = dir.open_with(&name, &options).map_err(|_| error())?;
                if !file.metadata().map_err(|_| error())?.is_file() {
                    return Err(error());
                }
                let mut bytes = Vec::new();
                file.take(4097)
                    .read_to_end(&mut bytes)
                    .map_err(|_| error())?;
                if bytes.len() > 4096 {
                    return Err(error());
                }
                let record: Record = serde_json::from_slice(&bytes).map_err(|_| error())?;
                if record.origin != origin || record.worker_index != index {
                    return Err(EngineError::Rejected(
                        "Persisted worker operation belongs to a different configured origin"
                            .into(),
                    ));
                }
                Some(record.pending)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            _ => return Err(error()),
        };
        let pid = supervisor.pid(index)?;
        Ok(Arc::new(Self {
            supervisor,
            dir,
            index,
            origin: origin.into(),
            _lock: lock,
            inner: Mutex::new(Inner {
                pending,
                pid,
                failed: false,
            }),
        }))
    }

    fn write(&self, inner: &mut Inner, pending: Option<Pending>) -> Result<(), EngineError> {
        if inner.failed {
            return Err(error());
        }
        let name = format!("analyzer-worker-{}.json", self.index);
        let result = if let Some(value) = &pending {
            let temp = format!(".analyzer-worker-{}.tmp", Uuid::new_v4());
            let result = (|| {
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use cap_std::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut file = self.dir.open_with(&temp, &options).map_err(|_| error())?;
                serde_json::to_writer(
                    &mut file,
                    &Record {
                        origin: self.origin.clone(),
                        worker_index: self.index,
                        pending: value.clone(),
                    },
                )
                .map_err(|_| error())?;
                file.write_all(b"\n").map_err(|_| error())?;
                file.sync_all().map_err(|_| error())?;
                self.dir
                    .rename(&temp, &self.dir, &name)
                    .map_err(|_| error())?;
                sync(&self.dir)
            })();
            if result.is_err() {
                let _ = self.dir.remove_file(&temp);
            }
            result
        } else {
            match self.dir.remove_file(&name) {
                Ok(()) => sync(&self.dir),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(_) => Err(error()),
            }
        };
        if result.is_err() {
            inner.failed = true;
            return result;
        }
        inner.pending = pending;
        Ok(())
    }

    pub(crate) fn ensure_ready(&self) -> Result<(), EngineError> {
        let inner = self.inner.lock().map_err(|_| error())?;
        if inner.failed {
            return Err(error());
        }
        if inner.pending.is_some() {
            return Err(EngineError::Rejected(format!(
                "Worker {} has an unresolved durable operation; use explicit supervisor recovery",
                self.index
            )));
        }
        if inner.pid.is_none()
            || self.supervisor.pid(self.index)? != inner.pid
            || self.supervisor.stopped(self.index)?
        {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    /// A caller holding an unassigned idle slot may inspect a replacement
    /// process using only the dedicated read-only inventory probe. Never
    /// consume or clear an existing durable HTTP/control record here.
    pub(crate) fn idle_probe_pid(&self) -> Result<u32, EngineError> {
        let inner = self.inner.lock().map_err(|_| error())?;
        if inner.failed || inner.pending.is_some() || self.supervisor.stopped(self.index)? {
            return Err(EngineError::OutcomeUnknown);
        }
        self.supervisor
            .pid(self.index)?
            .ok_or(EngineError::OutcomeUnknown)
    }

    pub(crate) fn confirm_idle_probe(&self, pid: u32) -> Result<(), EngineError> {
        let mut inner = self.inner.lock().map_err(|_| error())?;
        if inner.failed
            || inner.pending.is_some()
            || self.supervisor.pid(self.index)? != Some(pid)
            || self.supervisor.stopped(self.index)?
        {
            return Err(EngineError::OutcomeUnknown);
        }
        inner.pid = Some(pid);
        Ok(())
    }

    pub(crate) fn begin(&self, method: &str, path: &str) -> Result<u32, EngineError> {
        let mut inner = self.inner.lock().map_err(|_| error())?;
        if inner.failed || inner.pending.is_some() {
            return Err(EngineError::OutcomeUnknown);
        }
        let pid = inner.pid.ok_or(EngineError::OutcomeUnknown)?;
        if self.supervisor.pid(self.index)? != Some(pid) || self.supervisor.stopped(self.index)? {
            return Err(EngineError::OutcomeUnknown);
        }
        self.write(
            &mut inner,
            Some(Pending::Http {
                method: method.into(),
                path: path.into(),
                pid,
            }),
        )?;
        Ok(pid)
    }

    pub(crate) fn finish(&self, pid: u32) -> Result<(), EngineError> {
        let mut inner = self.inner.lock().map_err(|_| error())?;
        if !matches!(&inner.pending,Some(Pending::Http{pid:p,..}) if *p==pid)
            || self.supervisor.pid(self.index)? != Some(pid)
            || self.supervisor.stopped(self.index)?
        {
            return Err(EngineError::OutcomeUnknown);
        }
        self.write(&mut inner, None)
    }

    /// Persist the exact existing supervisor command before sending it.
    /// After a crash, the same command is observed rather than resent.
    pub(crate) fn prepare_control(
        &self,
        action: &str,
        heap: Option<u32>,
        before: Option<u32>,
    ) -> Result<bool, EngineError> {
        let mut inner = self.inner.lock().map_err(|_| error())?;
        if inner.failed {
            return Err(error());
        }
        if let Some(Pending::Control {
            action: old,
            heap: old_heap,
            before: old_before,
        }) = &inner.pending
        {
            if old != action || *old_heap != heap || *old_before != before {
                return Err(EngineError::Rejected(
                    "Different supervisor command is unconfirmed".into(),
                ));
            }
            return Ok(false);
        }
        self.write(
            &mut inner,
            Some(Pending::Control {
                action: action.into(),
                heap,
                before,
            }),
        )?;
        Ok(true)
    }

    pub(crate) fn complete_control(&self, pid: Option<u32>) -> Result<(), EngineError> {
        let mut inner = self.inner.lock().map_err(|_| error())?;
        if self.supervisor.pid(self.index)? != pid
            || self.supervisor.stopped(self.index)? != pid.is_none()
        {
            return Err(EngineError::OutcomeUnknown);
        }
        if !matches!(inner.pending, Some(Pending::Control { .. })) {
            return Err(EngineError::OutcomeUnknown);
        }
        self.write(&mut inner, None)?;
        inner.pid = pid;
        Ok(())
    }

    /// One-shot operator recovery when the router cannot start. A previously
    /// persisted control command is only reconciled, never sent a second time.
    /// No new HTTP analysis request is made until a new generation is proven.
    pub(crate) async fn recover_offline(
        &self,
        engine: &Engine,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        let pending = self.inner.lock().map_err(|_| error())?.pending.clone();
        let (action, heap, before, command) = match pending {
            Some(Pending::Control {
                action,
                heap,
                before,
            }) => (action, heap, before, None),
            _ => {
                let before = self.supervisor.pid(self.index)?;
                let stopped = self.supervisor.stopped(self.index)?;
                let (action, command) = match (before, stopped) {
                    (Some(_), false) => ("recover", Command::Restart),
                    (None, true) => ("start", Command::Start),
                    _ => {
                        return Err(EngineError::Rejected(
                            "Native worker generation is unavailable".into(),
                        ));
                    }
                };
                let send = self.prepare_control(action, None, before)?;
                (action.into(), None, before, send.then_some(command))
            }
        };
        let send = command.is_some();
        if let Some(command) = command {
            self.supervisor.send(self.index, command)?;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let pid = self.supervisor.pid(self.index)?;
            let stopped = self.supervisor.stopped(self.index)?;
            let confirmed = if action == "stop" {
                stopped && pid.is_none()
            } else {
                let changed = pid.is_some() && pid != before && !stopped;
                let heap_ok = action != "heap" || self.supervisor.heap(self.index)? == heap;
                let budget = deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .min(Duration::from_secs(2));
                changed && heap_ok && !budget.is_zero() && engine.recovery_idle(budget).await
            };
            if confirmed {
                self.complete_control(pid)?;
                return Ok(
                    json!({"worker_index":self.index,"action":action,"previous_pid":before,"pid":pid,"reconciled":true,"command_sent":send,"native_operation_replayed":false}),
                );
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineError::OutcomeUnknown);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}
