use super::*;

pub(crate) struct ControlRecord {
    pub action: String,
    pub heap: Option<u32>,
    pub before: Option<u32>,
}

pub(crate) struct RecoveryPlan {
    action: String,
    heap: Option<u32>,
    before: Option<u32>,
    command: Option<(crate::supervisor::CommandChannel, Command)>,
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

fn operation_changed() -> EngineError {
    EngineError::CallerRejected("Native operation changed; refresh worker status".into())
}

fn http_identity(inner: &Inner) -> Result<(Uuid, u32), EngineError> {
    if inner.failed {
        return Err(error());
    }
    match &inner.pending {
        Some(Pending::Http {
            operation_id: Some(id),
            pid,
            ..
        }) if Some(*pid) == inner.pid => Ok((*id, *pid)),
        _ => Err(operation_changed()),
    }
}

impl WorkerFence {
    /// One-shot operator recovery when the router cannot start. A previously
    /// persisted control command is only reconciled, never sent a second time.
    /// No new HTTP analysis request is made until a new generation is proven.
    pub(crate) async fn recover_offline(
        &self,
        engine: &Engine,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        self.recover_prepared(engine, timeout, self.recovery_plan()?)
            .await
    }

    pub(crate) async fn recover_prepared(
        &self,
        engine: &Engine,
        timeout: Duration,
        mut plan: RecoveryPlan,
    ) -> Result<Value, EngineError> {
        let command_sent = plan.command.is_some();
        if let Some((channel, command)) = plan.command.take() {
            channel.send(self.index, command)?;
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

    pub(crate) fn pending_http(&self) -> Result<(Uuid, u32), EngineError> {
        let inner = self.inner.lock().map_err(|_| error())?;
        http_identity(&inner)
    }

    /// Compare and replace one exact native operation while holding the same
    /// lock as finish(). Never fall back to restarting a now-idle worker.
    pub(crate) fn interrupt_http(
        &self,
        expected: (Uuid, u32),
    ) -> Result<RecoveryPlan, EngineError> {
        let mut inner = self.inner.lock().map_err(|_| error())?;
        if http_identity(&inner)? != expected
            || self.supervisor.pid(self.index)? != Some(expected.1)
            || self.supervisor.stopped(self.index)?
        {
            return Err(operation_changed());
        }
        self.prepare_interruption(&mut inner, expected.1)
    }

    fn prepare_interruption(
        &self,
        inner: &mut Inner,
        pid: u32,
    ) -> Result<RecoveryPlan, EngineError> {
        let channel = self.supervisor.command_channel()?;
        let before = Some(pid);
        let pending = Pending::Control {
            action: "recover".into(),
            heap: None,
            before,
            interrupted: inner.pending.clone().map(Box::new),
        };
        self.write(inner, Some(pending))?;
        Ok(RecoveryPlan {
            action: "recover".into(),
            heap: None,
            before,
            command: Some((channel, Command::Restart)),
        })
    }

    pub(crate) fn pending_control(&self) -> Result<Option<ControlRecord>, EngineError> {
        let inner = self.inner.lock().map_err(|_| error())?;
        if inner.failed {
            return Err(error());
        }
        Ok(match &inner.pending {
            Some(Pending::Control {
                action,
                heap,
                before,
                ..
            }) => Some(ControlRecord {
                action: action.clone(),
                heap: *heap,
                before: *before,
            }),
            _ => None,
        })
    }

    fn recovery_plan(&self) -> Result<RecoveryPlan, EngineError> {
        if let Some(record) = self.pending_control()? {
            return Ok(RecoveryPlan {
                action: record.action,
                heap: record.heap,
                before: record.before,
                command: None,
            });
        }
        self.fresh_recovery_plan()
    }

    fn fresh_recovery_plan(&self) -> Result<RecoveryPlan, EngineError> {
        let before = self.supervisor.pid(self.index)?;
        let stopped = self.supervisor.stopped(self.index)?;
        let (action, command) = recovery_command(before, stopped)?;
        let channel = self.supervisor.command_channel()?;
        let send = self.prepare_control(action, None, before)?;
        Ok(RecoveryPlan {
            action: action.into(),
            heap: None,
            before,
            command: send.then_some((channel, command)),
        })
    }

    fn heap_matches(&self, plan: &RecoveryPlan) -> Result<bool, EngineError> {
        Ok(plan.action != "heap" || self.supervisor.heap(self.index)? == plan.heap)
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
        let heap_ok = self.heap_matches(plan)?;
        let confirmed = changed && heap_ok && Self::idle_before(engine, deadline).await;
        Ok(RecoveryObservation { pid, confirmed })
    }

    async fn idle_before(engine: &Engine, deadline: tokio::time::Instant) -> bool {
        let budget = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(Duration::from_secs(2));
        !budget.is_zero() && engine.recovery_idle(budget).await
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
            project_id: None,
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

    #[cfg(unix)]
    fn worker_root() -> (tempfile::TempDir, std::fs::File) {
        let root = tempfile::tempdir().unwrap();
        let workers = root.path().join("workers");
        std::fs::create_dir(&workers).unwrap();
        std::fs::write(workers.join("worker-0.pid"), "321\n").unwrap();
        let fifo = root.path().join("worker-control.fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(fifo)
            .unwrap();
        (root, reader)
    }

    #[cfg(unix)]
    #[test]
    fn emergency_recovery_rejects_finished_or_replaced_http() {
        let (root, _reader) = worker_root();
        let supervisor = Supervisor::new(root.path()).unwrap();
        let fence = WorkerFence::open(supervisor, 0, "http://local:8089/").unwrap();
        let id = Uuid::new_v4();
        let pid = fence.begin("POST", "/test", id).unwrap();
        let expected = fence.pending_http().unwrap();
        fence.finish(pid).unwrap();
        assert!(fence.interrupt_http(expected).is_err());
        let next = Uuid::new_v4();
        fence.begin("POST", "/test", next).unwrap();
        assert!(fence.interrupt_http(expected).is_err());
        assert_eq!(fence.pending_http().unwrap(), (next, pid));
        let _plan = fence.interrupt_http((next, pid)).unwrap();
        assert!(fence.finish(pid).is_err());
        assert!(fence.pending_control().unwrap().is_some());
        assert!(fence.interrupt_http((next, pid)).is_err());
    }
}
