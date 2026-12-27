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
        #[serde(default)]
        operation_id: Option<uuid::Uuid>,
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

fn previous_control(
    pending: &Option<Pending>,
    action: &str,
    heap: Option<u32>,
    before: Option<u32>,
) -> Result<bool, EngineError> {
    if let Some(Pending::Control {
        action: old,
        heap: old_heap,
        before: old_before,
    }) = pending
    {
        if old != action || *old_heap != heap || *old_before != before {
            return Err(EngineError::Rejected(
                "Different supervisor command is unconfirmed".into(),
            ));
        }
        return Ok(true);
    }
    Ok(false)
}

fn write_pending_bytes(
    file: &mut cap_std::fs::File,
    origin: &str,
    index: usize,
    pending: &Pending,
) -> Result<(), EngineError> {
    serde_json::to_writer(
        &mut *file,
        &Record {
            origin: origin.into(),
            worker_index: index,
            pending: pending.clone(),
        },
    )
    .map_err(|_| error())?;
    file.write_all(b"\n").map_err(|_| error())?;
    file.sync_all().map_err(|_| error())
}

fn pending_write_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn lock_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

fn worker_lock(dir: &Dir, index: usize) -> Result<std::fs::File, EngineError> {
    let name = format!("analyzer-worker-{index}.lock");
    let file = dir.open_with(&name, &lock_options()).map_err(|_| error())?;
    if !file.metadata().map_err(|_| error())?.is_file() {
        return Err(error());
    }
    let file = file.into_std();
    #[cfg(unix)]
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
        |_| EngineError::Rejected("Another Ghidra router owns this native worker journal".into()),
    )?;
    #[cfg(not(unix))]
    return Err(EngineError::Configuration);
    Ok(file)
}

fn pending_read_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

fn read_pending_record(
    dir: &Dir,
    name: &str,
    index: usize,
    origin: &str,
) -> Result<Pending, EngineError> {
    let file = dir
        .open_with(name, &pending_read_options())
        .map_err(|_| error())?;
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
    verify_record_identity(&record, index, origin)?;
    Ok(record.pending)
}

fn verify_record_identity(record: &Record, index: usize, origin: &str) -> Result<(), EngineError> {
    if record.origin != origin || record.worker_index != index {
        return Err(EngineError::Rejected(
            "Persisted worker operation belongs to a different configured origin".into(),
        ));
    }
    Ok(())
}

fn read_pending(dir: &Dir, index: usize, origin: &str) -> Result<Option<Pending>, EngineError> {
    let name = format!("analyzer-worker-{index}.json");
    match dir.symlink_metadata(&name) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 4096 => {
            Ok(Some(read_pending_record(dir, &name, index, origin)?))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(error()),
    }
}

struct RecoveryPlan {
    action: String,
    heap: Option<u32>,
    before: Option<u32>,
    command: Option<Command>,
}

struct RecoveryObservation {
    pid: Option<u32>,
    confirmed: bool,
}

fn recovery_command(
    before: Option<u32>,
    stopped: bool,
) -> Result<(&'static str, Command), EngineError> {
    match (before, stopped) {
        (Some(_), false) => Ok(("recover", Command::Restart)),
        (None, true) => Ok(("start", Command::Start)),
        _ => Err(EngineError::Rejected(
            "Native worker generation is unavailable".into(),
        )),
    }
}

impl WorkerFence {
    pub(crate) fn open(
        supervisor: Supervisor,
        index: usize,
        origin: &str,
    ) -> Result<Arc<Self>, EngineError> {
        let dir = supervisor.directory()?;
        let lock = worker_lock(&dir, index)?;
        let pending = read_pending(&dir, index, origin)?;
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
        let result = match &pending {
            Some(value) => self.persist_pending(value),
            None => self.clear_pending(),
        };
        if result.is_err() {
            inner.failed = true;
            return result;
        }
        inner.pending = pending;
        Ok(())
    }

    fn persist_pending(&self, value: &Pending) -> Result<(), EngineError> {
        let temp = format!(".analyzer-worker-{}.tmp", Uuid::new_v4());
        let target = format!("analyzer-worker-{}.json", self.index);
        let result = self.persist_temp_record(&temp, &target, value);
        if result.is_err() {
            let _ = self.dir.remove_file(&temp);
        }
        result
    }

    fn persist_temp_record(
        &self,
        temp: &str,
        target: &str,
        value: &Pending,
    ) -> Result<(), EngineError> {
        let mut file = self
            .dir
            .open_with(temp, &pending_write_options())
            .map_err(|_| error())?;
        write_pending_bytes(&mut file, &self.origin, self.index, value)?;
        self.dir
            .rename(temp, &self.dir, target)
            .map_err(|_| error())?;
        sync(&self.dir)
    }

    fn clear_pending(&self) -> Result<(), EngineError> {
        let target = format!("analyzer-worker-{}.json", self.index);
        match self.dir.remove_file(&target) {
            Ok(()) => sync(&self.dir),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(error()),
        }
    }

    /// A persisted operation must remain fenced, but need not disable other workers.
    /// Expose bounded, non-secret journal evidence to agents without clearing it.
    pub(crate) fn pending_diagnostic(&self) -> Result<Option<Value>, EngineError> {
        let inner = self.inner.lock().map_err(|_| error())?;
        if inner.failed {
            return Err(error());
        }
        Ok(inner.pending.as_ref().map(|pending| match pending {
            Pending::Http { method, path, pid, operation_id } => json!({
                "kind": "http","operation_id":operation_id, "method": method, "path": path, "previous_pid": pid,
                "outcome": "unknown"
            }),
            Pending::Control { action, before, .. } => json!({
                "kind": "control", "action": action, "previous_pid": before,
                "outcome": "unknown"
            }),
        }))
    }

    pub(crate) fn has_pending_operation(&self) -> Result<bool, EngineError> {
        let inner = self.inner.lock().map_err(|_| error())?;
        if inner.failed {
            return Err(error());
        }
        Ok(inner.pending.is_some())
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

    pub(crate) fn begin(
        &self,
        method: &str,
        path: &str,
        id: uuid::Uuid,
    ) -> Result<u32, EngineError> {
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
                operation_id: Some(id),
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
        if previous_control(&inner.pending, action, heap, before)? {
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
        let plan = self.recovery_plan()?;
        let command_sent = plan.command.is_some();
        if let Some(command) = plan.command {
            self.supervisor.send(self.index, command)?;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let observation = self.recovery_observation(engine, &plan, deadline).await?;
            if observation.confirmed {
                self.complete_control(observation.pid)?;
                return Ok(self.recovery_receipt(&plan, observation.pid, command_sent));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineError::OutcomeUnknown);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn recovery_plan(&self) -> Result<RecoveryPlan, EngineError> {
        let pending = self.inner.lock().map_err(|_| error())?.pending.clone();
        if let Some(Pending::Control {
            action,
            heap,
            before,
        }) = pending
        {
            return Ok(RecoveryPlan {
                action,
                heap,
                before,
                command: None,
            });
        }
        self.fresh_recovery_plan()
    }

    fn fresh_recovery_plan(&self) -> Result<RecoveryPlan, EngineError> {
        let before = self.supervisor.pid(self.index)?;
        let stopped = self.supervisor.stopped(self.index)?;
        let (action, command) = recovery_command(before, stopped)?;
        let send = self.prepare_control(action, None, before)?;
        Ok(RecoveryPlan {
            action: action.into(),
            heap: None,
            before,
            command: send.then_some(command),
        })
    }

    async fn recovery_observation(
        &self,
        engine: &Engine,
        plan: &RecoveryPlan,
        deadline: tokio::time::Instant,
    ) -> Result<RecoveryObservation, EngineError> {
        let pid = self.supervisor.pid(self.index)?;
        let stopped = self.supervisor.stopped(self.index)?;
        if plan.action == "stop" {
            return Ok(RecoveryObservation {
                pid,
                confirmed: stopped && pid.is_none(),
            });
        }
        let changed = pid.is_some() && pid != plan.before && !stopped;
        let heap_ok = plan.action != "heap" || self.supervisor.heap(self.index)? == plan.heap;
        let budget = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(Duration::from_secs(2));
        let confirmed =
            changed && heap_ok && !budget.is_zero() && engine.recovery_idle(budget).await;
        Ok(RecoveryObservation { pid, confirmed })
    }

    fn recovery_receipt(&self, plan: &RecoveryPlan, pid: Option<u32>, sent: bool) -> Value {
        json!({
            "worker_index":self.index,"action":plan.action,
            "previous_pid":plan.before,"pid":pid,"reconciled":true,
            "command_sent":sent,"native_operation_replayed":false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_requires_known_running_or_confirmed_stopped_generation() {
        assert!(matches!(
            recovery_command(Some(100), false),
            Ok(("recover", Command::Restart))
        ));
        assert!(matches!(
            recovery_command(None, true),
            Ok(("start", Command::Start))
        ));
        assert!(recovery_command(Some(100), true).is_err());
        assert!(recovery_command(None, false).is_err());
    }

    #[test]
    fn durable_operation_rejects_changed_worker_origin_or_index() {
        let record = Record {
            origin: "http://native:8089/".into(),
            worker_index: 2,
            pending: Pending::Http {
                operation_id: None,
                method: "POST".into(),
                path: "/mutate".into(),
                pid: 100,
            },
        };
        assert!(verify_record_identity(&record, 2, "http://native:8089/").is_ok());
        assert!(verify_record_identity(&record, 1, "http://native:8089/").is_err());
        assert!(verify_record_identity(&record, 2, "http://other/").is_err());
    }
}
