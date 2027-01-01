use super::*;

fn restore_record(value: &Value) -> Result<Project, EngineError> {
    Ok(Project {
        name: value
            .get("project")
            .and_then(Value::as_str)
            .ok_or(EngineError::InvalidResponse)?
            .into(),
        path: value
            .get("project_path")
            .and_then(Value::as_str)
            .ok_or(EngineError::InvalidResponse)?
            .into(),
    })
}

fn validated_restore_result(
    value: &Value,
    body: &Arguments,
    record: &Project,
    old_id: &str,
    new_id: &str,
) -> Result<(), EngineError> {
    if value.get("success") != Some(&Value::Bool(true))
        || body.get("project_name").and_then(Value::as_str) != Some(record.name.as_str())
        || new_id == old_id
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

fn restore_failure_is_uncertain(result: &Result<Value, EngineError>) -> bool {
    result.is_err()
        && !matches!(
            result,
            Err(EngineError::Rejected(_) | EngineError::CallerRejected(_) | EngineError::Queue(_))
        )
}

impl ProjectLease<'_> {
    async fn finalize_restore(
        &mut self,
        old_id: &str,
        body: &Arguments,
        result: Result<Value, EngineError>,
        info: &Value,
    ) -> Result<Value, EngineError> {
        if info.get("has_project") == Some(&Value::Bool(false)) {
            return self.accept_restored_project(old_id, body, result).await;
        }
        if self.keep_previous_project(info, &result) {
            return result;
        }
        Err(EngineError::OutcomeUnknown)
    }

    fn finalize_job_request(
        &mut self,
        result: Result<Value, EngineError>,
        previous: Slot,
    ) -> Result<Value, EngineError> {
        if result.as_ref().is_ok_and(Value::is_object)
            || matches!(result, Err(EngineError::Queue(_)))
        {
            *self.state = previous;
        } else if result.is_ok() {
            return Err(EngineError::OutcomeUnknown);
        }
        result
    }
}
impl ProjectLease<'_> {
    async fn restore_info(&self) -> Result<Value, EngineError> {
        self.worker
            .engine
            .request(NativeCall {
                method: Method::GET,
                path: "/get_project_info",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await
    }

    async fn accept_restored_project(
        &mut self,
        old_id: &str,
        body: &Arguments,
        result: Result<Value, EngineError>,
    ) -> Result<Value, EngineError> {
        let mut routes = self.pool.routes.lock().await;
        if routes.assignments.get(old_id) != Some(&self.index) {
            return Err(EngineError::OutcomeUnknown);
        }
        routes.assignments.remove(old_id);
        self.worker.rebind();
        self.worker.engine.bind_project(None);
        self.pool.forget_project(old_id);
        *self.state = Slot::Idle;
        let mut value = result?;
        let record = restore_record(&value)?;
        let new_id = record.id()?;
        validated_restore_result(&value, body, &record, old_id, &new_id)?;
        routes.records.insert(new_id.clone(), record);
        value["project_id"] = json!(new_id);
        value["session"] = json!("available");
        Ok(value)
    }

    fn keep_previous_project(&mut self, info: &Value, result: &Result<Value, EngineError>) -> bool {
        if result.is_err()
            && info.get("has_project") == Some(&Value::Bool(true))
            && info.get("project_name").and_then(Value::as_str) == Some(self.project.name.as_str())
        {
            *self.state = Slot::Active(self.project.clone());
            return true;
        }
        false
    }
}
impl ProjectLease<'_> {
    pub(crate) async fn features(&mut self) -> WorkerFeatures {
        if let Some(features) = self.features {
            return features;
        }
        let mut flags = WorkerFeatures::default();
        if let Ok(schema) = self.worker.engine.probe_schema().await {
            for tool in schema.tools.iter().filter(|t| t.method == "GET") {
                Self::update_features(&mut flags, tool);
            }
        }
        self.features = Some(flags);
        flags
    }

    fn update_features(flags: &mut WorkerFeatures, tool: &crate::engine::NativeTool) {
        let has = |name, kind| {
            tool.params
                .iter()
                .any(|p| p.name == name && p.kind == kind && p.source == "query")
        };
        match tool.path.as_str() {
            "/decompile_function" => {
                flags.structured_export = has("functions", "string") && has("structured", "boolean")
            }
            "/verify_firmware_evidence" => {
                flags.parallel_readback = tool.params.len() == 1 && has("program", "string")
            }
            _ => {}
        }
    }

    pub(crate) fn confirmed(&self) -> bool {
        *self.state != Slot::Uncertain
    }

    // A restore can leave the worker confirmed idle before its transfer cleanup.
    fn require_confirmed(&self) -> Result<(), EngineError> {
        self.confirmed()
            .then_some(())
            .ok_or(EngineError::OutcomeUnknown)
    }

    pub(crate) async fn request(&mut self, call: ProjectCall<'_>) -> Result<Value, EngineError> {
        self.require_confirmed()?;
        let delay = self.pool.autosave_delay();
        if let Some(queued) = self.prepare_call(&call, delay).await? {
            return Ok(queued);
        }
        let changed = autosave::mutation(&call);
        let (path, selector) = (call.path, call.query.get("program"));
        let mut result = self.dispatch_call(call).await;
        let pending =
            path != crate::bulk::BATCH || result.as_ref().is_ok_and(autosave::pending_batch_change);
        if changed && pending {
            self.record_change(&mut result, false, delay).await;
        }
        if let Ok(value) = &result {
            self.reconcile_save(path, selector, value).await?;
        }
        result
    }

    pub(super) async fn dispatch_call(
        &mut self,
        call: ProjectCall<'_>,
    ) -> Result<Value, EngineError> {
        let previous = std::mem::replace(&mut *self.state, Slot::Uncertain);
        let guard = self.pool.coverage.watch(&self.project, &call);
        let result = guard.run(self.worker.engine.request(call)).await;
        if result.is_ok()
            || matches!(
                &result,
                Err(EngineError::Rejected(_)
                    | EngineError::CallerRejected(_)
                    | EngineError::Queue(_))
            )
        {
            *self.state = previous;
        }
        result
    }

    pub(crate) fn worker_index(&self) -> usize {
        self.index
    }

    pub(crate) fn project_id(&self) -> Result<String, EngineError> {
        self.project.id()
    }

    /// Managed job retains native success=false payloads and console output.
    pub(crate) async fn job_request(
        &mut self,
        request: &crate::dispatch::NativeRequest,
    ) -> Result<Value, EngineError> {
        self.job_operation(request, uuid::Uuid::new_v4(), None)
            .await
    }

    pub(crate) async fn job_operation(
        &mut self,
        request: &crate::dispatch::NativeRequest,
        id: uuid::Uuid,
        cancel: Option<&mut tokio::sync::watch::Receiver<bool>>,
    ) -> Result<Value, EngineError> {
        self.require_active()?;
        let call = autosave::job_call(request);
        let delay = self.pool.autosave_delay();
        self.before_job(&call, delay).await?;
        let previous = std::mem::replace(&mut *self.state, Slot::Uncertain);
        let changed = autosave::mutation(&call);
        let guard = self.pool.coverage.watch(&self.project, &call);
        let native = self.worker.engine.tracked_request(call, id, cancel);
        let mut result = self.finalize_job_request(guard.run(native).await, previous);
        if changed {
            self.record_change(&mut result, true, delay).await;
        }
        if let Ok(value) = &result {
            self.reconcile_save(&request.path, request.query.get("program"), value)
                .await?;
        }
        result
    }
    pub(crate) async fn post(
        &mut self,
        path: &str,
        body: Arguments,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        let query = BTreeMap::new();
        self.request(ProjectCall {
            method: Method::POST,
            path,
            query: &query,
            body: Some(&body),
            timeout,
        })
        .await
    }

    fn require_active(&self) -> Result<(), EngineError> {
        if !matches!(*self.state, Slot::Active(_)) {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn dispatch_restore(
        &mut self,
        body: &Arguments,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        *self.state = Slot::Uncertain;
        self.worker
            .engine
            .request(NativeCall {
                method: Method::POST,
                path: "/restore_project",
                query: &BTreeMap::new(),
                body: Some(body),
                timeout,
            })
            .await
    }

    /// Native restore closes the previous project and leaves the new one on disk.
    pub(crate) async fn restore(
        &mut self,
        body: Arguments,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        self.require_active()?;
        if let Some(parent) = body.get("parent_dir").and_then(Value::as_str) {
            crate::project_storage::check_parent(std::path::Path::new(parent))?;
        }
        self.flush_changes().await?;
        let old_id = self.project.id()?;
        let result = self.dispatch_restore(&body, timeout).await;
        self.pool.coverage.project(&old_id);
        if restore_failure_is_uncertain(&result) {
            return result;
        }
        let info = self.restore_info().await?;
        self.finalize_restore(&old_id, &body, result, &info).await
    }
}

impl ProjectPool {
    pub(crate) async fn assigned_worker(&self, id: &str) -> Result<usize, EngineError> {
        self.routes
            .lock()
            .await
            .assignments
            .get(id)
            .copied()
            .ok_or_else(|| {
                EngineError::CallerRejected("Project is not open; call open_project first".into())
            })
    }

    pub(super) fn confirmed_lease_project(
        worker: &Worker,
        state: &mut Slot,
        id: &str,
    ) -> Result<Project, EngineError> {
        Self::require_worker_enabled(worker)?;
        if let Err(error) = worker.engine.ensure_worker_ready() {
            *state = Slot::Uncertain;
            return Err(error);
        }
        let Slot::Active(project) = state else {
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        };
        if project.id()? != id {
            return Err(EngineError::CallerRejected(
                "Project assignment changed".into(),
            ));
        }
        Ok(project.clone())
    }

    fn session_state(&self, index: Option<usize>) -> (&'static str, bool) {
        match index {
            None => ("available", false),
            Some(index) => match self.workers[index].state.try_lock() {
                Ok(state) if matches!(*state, Slot::Active(_)) => ("active", false),
                Ok(_) => ("uncertain", false),
                Err(_) => ("active", true),
            },
        }
    }

    fn operation_id(value: &Value) -> Option<uuid::Uuid> {
        value.as_str().and_then(|v| uuid::Uuid::parse_str(v).ok())
    }
    pub(crate) async fn attach_native_status(&self, job: &mut Value) {
        if !matches!(job["state"].as_str(), Some("running" | "outcome_unknown"))
            || !matches!(job["operation"].as_str(), Some("behavior" | "script"))
        {
            return;
        }
        let Some(worker) = job["worker_index"]
            .as_u64()
            .and_then(|i| self.workers.get(i as usize))
        else {
            return;
        };
        let Some(id) = Self::operation_id(&job["native_operation_id"]) else {
            return;
        };
        if let Ok(status) = worker.engine.operation_status(id, false).await {
            job["native_operation"] = status;
        }
    }

    pub(crate) async fn cancel_pending_native(&self, index: usize) -> Result<usize, EngineError> {
        let worker = self
            .workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let Some(pending) = worker.engine.pending_diagnostic()? else {
            return Ok(0);
        };
        let Some(id) = Self::operation_id(&pending["operation_id"]) else {
            return Ok(0);
        };
        let status = worker.engine.operation_status(id, false).await;
        if !status.is_ok_and(|s| s["state"] == "queued") {
            return Ok(0);
        }
        let receipt = worker.engine.operation_status(id, true).await?;
        Ok(usize::from(receipt["state"] == "cancelled"))
    }

    pub(crate) fn clear_waiters(&self, index: usize) -> Result<usize, EngineError> {
        let worker = self
            .workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let count = worker.clear.receiver_count();
        worker.clear.send_replace(());
        Ok(count)
    }

    pub(crate) async fn lease(&self, id: &str) -> Result<ProjectLease<'_>, EngineError> {
        self.lease_for(id, false).await
    }

    pub(crate) async fn lease_for(
        &self,
        id: &str,
        managed: bool,
    ) -> Result<ProjectLease<'_>, EngineError> {
        let index = self.assigned_worker(id).await?;
        let worker = &self.workers[index];
        let mut state = Self::wait_worker(worker, managed).await?;
        let project = Self::confirmed_lease_project(worker, &mut state, id)?;
        Ok(ProjectLease {
            _operation: ProjectOperation::new(worker),
            passive: false,
            pool: self,
            worker,
            features: None,
            state,
            project,
            index,
        })
    }

    async fn wait_worker(
        worker: &Worker,
        managed: bool,
    ) -> Result<tokio::sync::MutexGuard<'_, Slot>, EngineError> {
        // Direct operations wait for the project's exclusive worker; cancellation
        // while waiting drops the future without dispatching a native request.

        let _waiting = Waiting::new(&worker.queued)?;
        if worker.releasing.try_lock().is_err() {
            return Err(EngineError::CallerRejected("Project is closing".into()));
        }
        let mut clear = (!managed).then(|| worker.clear.subscribe());

        tokio::select! {
            biased;
            _ = async { if let Some(rx) = clear.as_mut() { let _ = rx.changed().await; } }, if !managed => Err(EngineError::Queue("cancelled")),
            result = tokio::time::timeout(Duration::from_secs(30), worker.state.lock()) => result.map_err(|_| EngineError::Queue("queue_timeout")),
        }
    }
    pub async fn call(&self, id: &str, request: ProjectCall<'_>) -> Result<Value, EngineError> {
        self.lease(id).await?.request(request).await
    }

    pub async fn session_info(&self, id: &str) -> Result<Value, EngineError> {
        let save_status = self.save_status(id).await;
        let routes = self.routes.lock().await;
        let project = routes
            .records
            .get(id)
            .ok_or_else(|| EngineError::CallerRejected("Unknown project_id".into()))?;
        let index = routes.assignments.get(id).copied();
        let (session, running) = self.session_state(index);
        Ok(
            json!({"project_id":id,"name":project.name,"path":project.path,
            "session":session,"worker_index":index,"running":running,
            "autosave_pending":save_status=="pending","autosave_status":save_status,
            "session_generation":self.activity.generation(id),
            "in_flight":usize::from(running),"queued":index.map(|i| self.workers[i].queued.load(Ordering::Acquire)).unwrap_or(0)}),
        )
    }

    pub(crate) fn lifecycle(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, EngineError> {
        self.allocation
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project routing is busy".into()))
    }
}
