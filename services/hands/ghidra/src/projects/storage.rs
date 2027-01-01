use super::*;

impl ProjectLease<'_> {
    pub(crate) fn repository_identity(&self) -> Option<String> {
        self.pool
            .storage
            .as_ref()?
            .repository_identity(&self.project)
    }
}

impl ProjectPool {
    pub(crate) async fn repository_identity(&self, id: &str) -> Option<String> {
        let storage = self.storage.as_ref()?;
        let project = self.routes.lock().await.records.get(id)?.clone();
        storage.repository_identity(&project)
    }
}

struct RenameEvidence<'a> {
    destination: &'a Project,
    old: (bool, bool),
    new: (bool, bool),
}

impl<'a> RenameEvidence<'a> {
    fn read(source: &StorageTarget<'_>, destination: &'a Project) -> Result<Self, EngineError> {
        Ok(Self {
            destination,
            old: source.storage.presence(&source.record)?,
            new: source.storage.presence(destination)?,
        })
    }

    fn require_unchanged_paths(&self) -> Result<(), EngineError> {
        if self.old != (true, true) || self.new != (false, false) {
            return Err(EngineError::CallerRejected(
                "Project storage changed during rename preparation".into(),
            ));
        }
        Ok(())
    }
}

impl ProjectPool {
    fn check_nested_assignments(routes: &Routes, record: &Project) -> Result<(), EngineError> {
        let folder = std::path::Path::new(&record.path).with_extension("rep");
        for id in routes.assignments.keys() {
            let active = routes.records.get(id).ok_or(EngineError::OutcomeUnknown)?;
            if std::path::Path::new(&active.path).starts_with(&folder) {
                return Err(EngineError::CallerRejected(
                    "An active project uses this directory".into(),
                ));
            }
        }
        Ok(())
    }

    async fn storage_target<'a>(
        &self,
        id: &'a str,
        storage: &'a ProjectStorage,
    ) -> Result<StorageTarget<'a>, EngineError> {
        let routes = self.routes.lock().await;
        let record = routes.records.get(id).cloned().ok_or(EngineError::Invalid(
            "Unknown project_id; call list_projects first",
        ))?;
        let assigned = routes.assignments.get(id).copied();
        Self::check_nested_assignments(&routes, &record)?;
        if storage.presence(&record)? != (true, true) {
            return Err(EngineError::Rejected(
                "Project storage is incomplete; manual inspection required".into(),
            ));
        }
        Ok(StorageTarget {
            storage,
            record,
            id,
            assigned,
        })
    }

    fn idle_storage_worker(&self) -> Result<usize, EngineError> {
        self.workers
            .iter()
            .enumerate()
            .find_map(|(index, worker)| {
                (worker.enabled.load(Ordering::Acquire)
                    && worker
                        .state
                        .try_lock()
                        .is_ok_and(|state| *state == Slot::Idle))
                .then_some(index)
            })
            .ok_or_else(|| EngineError::Rejected("No idle eligible worker".into()))
    }

    async fn checked_storage_worker(
        &self,
        target: &StorageTarget<'_>,
        index: usize,
        state: &mut Slot,
    ) -> Result<(), EngineError> {
        if target.assigned.is_some() {
            self.close_locked(index, state, target.id).await?;
        }
        if *state != Slot::Idle || !Self::native_idle(&self.workers[index]).await? {
            *state = Slot::Uncertain;
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn send_delete(
        &self,
        target: &StorageTarget<'_>,
        index: usize,
        state: &mut Slot,
    ) -> Result<(), EngineError> {
        let worker = &self.workers[index];
        let result = Self::management_post(worker, "/delete_project", &target.request()).await;
        let result = self
            .release_on_queue_rejection(target.id, state, result)
            .await?;
        if result["success"] != true
            || target.storage.presence(&target.record)? != (false, false)
            || !Self::native_idle(worker).await?
        {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    // Only the original dispatch can prove that no mutation took place.
    async fn release_on_queue_rejection(
        &self,
        id: &str,
        state: &mut Slot,
        result: Result<Value, EngineError>,
    ) -> Result<Value, EngineError> {
        if matches!(result, Err(EngineError::Queue(_))) {
            self.routes.lock().await.assignments.remove(id);
            *state = Slot::Idle;
        }
        result
    }

    async fn finish_delete(&self, target: &StorageTarget<'_>, state: &mut Slot) -> Value {
        let mut routes = self.routes.lock().await;
        routes.assignments.remove(target.id);
        routes.records.remove(target.id);
        self.overview_changed();
        self.recent.remove(target.id);
        *state = Slot::Idle;
        target.receipt()
    }

    async fn delete_candidate(
        &self,
        target: &StorageTarget<'_>,
        index: usize,
    ) -> Result<Value, EngineError> {
        let worker = &self.workers[index];
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Worker is busy".into()))?;
        self.checked_storage_worker(target, index, &mut state)
            .await?;
        *state = Slot::Uncertain;
        self.routes
            .lock()
            .await
            .assignments
            .insert(target.id.into(), index);
        self.send_delete(target, index, &mut state).await?;
        Ok(self.finish_delete(target, &mut state).await)
    }

    /// A rename changes the path-derived ID. Hold the lifecycle gate until both
    /// filesystem postconditions and the replacement route have been verified.
    pub async fn rename_project(&self, id: &str, name: &str) -> Result<Value, EngineError> {
        let storage = self.storage.as_ref().ok_or(EngineError::Invalid(
            "read-only project storage not configured",
        ))?;
        let _allocation = self.lifecycle()?;
        let source = self.storage_target(id, storage).await?;
        if source.assigned.is_some() {
            return Err(EngineError::CallerRejected(
                "Close the project before renaming it".into(),
            ));
        }
        let dest = self.rename_destination(&source, storage, name).await?;
        self.prepare_storage(management::StorageAccess::Rename)
            .await?;
        self.rename_closed(&source, &dest, dest.id()?).await
    }

    async fn rename_destination(
        &self,
        source: &StorageTarget<'_>,
        storage: &ProjectStorage,
        name: &str,
    ) -> Result<Project, EngineError> {
        let parent = std::path::Path::new(&source.record.path)
            .parent()
            .and_then(std::path::Path::to_str)
            .ok_or(EngineError::InvalidResponse)?;
        let dest = storage.destination(name, parent)?;
        storage.require_absent(&dest)?;
        let routes = self.routes.lock().await;
        Self::check_nested_assignments(&routes, &dest)?;
        if routes.assignments.contains_key(&dest.id()?) {
            return Err(EngineError::CallerRejected("Destination is in use".into()));
        }
        Ok(dest)
    }

    async fn rename_closed(
        &self,
        source: &StorageTarget<'_>,
        dest: &Project,
        new_id: String,
    ) -> Result<Value, EngineError> {
        let index = self.idle_storage_worker()?;
        let worker = &self.workers[index];
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Worker is busy".into()))?;
        self.checked_storage_worker(source, index, &mut state)
            .await?;
        // Idle probes can take time. Recheck both file pairs before dispatch.
        RenameEvidence::read(source, dest)?.require_unchanged_paths()?;
        self.dispatch_rename(&mut state, (worker, source, dest, new_id))
            .await
    }

    async fn dispatch_rename(
        &self,
        state: &mut Slot,
        (worker, source, dest, new_id): RenameInputs<'_, '_, '_, '_>,
    ) -> Result<Value, EngineError> {
        let mut body = source.request();
        body.insert("newName".into(), json!(dest.name));
        self.routes
            .lock()
            .await
            .assignments
            .insert(source.id.into(), self.worker_index(worker)?);
        *state = Slot::Uncertain;
        let reply = self.send_rename(worker, &body).await;
        if matches!(reply, Err(EngineError::Queue(_))) {
            return self
                .release_on_queue_rejection(source.id, state, reply)
                .await;
        }
        self.finish_rename(state, (worker, source, dest, new_id), reply)
            .await
    }

    async fn send_rename(
        &self,
        worker: &Worker,
        body: &crate::engine::Arguments,
    ) -> Result<Value, EngineError> {
        worker
            .engine
            .request(NativeCall {
                method: Method::POST,
                path: "/rename_project",
                query: &BTreeMap::new(),
                body: Some(body),
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await
    }

    pub(super) fn worker_index(&self, worker: &Worker) -> Result<usize, EngineError> {
        self.workers
            .iter()
            .position(|candidate| std::ptr::eq(candidate, worker))
            .ok_or(EngineError::InvalidResponse)
    }

    async fn finish_rename(
        &self,
        state: &mut Slot,
        (worker, source, dest, new_id): RenameInputs<'_, '_, '_, '_>,
        reply: Result<Value, EngineError>,
    ) -> Result<Value, EngineError> {
        let evidence = RenameEvidence::read(source, dest)?;
        if !Self::native_idle(worker).await? {
            return Err(EngineError::OutcomeUnknown);
        }
        let mut routes = self.routes.lock().await;
        Self::confirm_rename_reply(&mut routes, state, source.id, reply, evidence)?;
        routes.assignments.remove(source.id);
        routes.records.remove(source.id);
        self.overview_changed();
        self.recent.remove(source.id);
        self.recent.used(&new_id);
        routes.records.insert(new_id.clone(), dest.clone());
        *state = Slot::Idle;
        Ok(
            json!({"renamed":true,"previous_project_id":source.id,"previous_name":source.record.name,
            "project_id":new_id,"name":dest.name,"path":dest.path,"session":"available"}),
        )
    }

    fn confirm_rename_reply(
        routes: &mut Routes,
        state: &mut Slot,
        source_id: &str,
        reply: Result<Value, EngineError>,
        RenameEvidence {
            destination: dest,
            old,
            new,
        }: RenameEvidence<'_>,
    ) -> Result<(), EngineError> {
        match reply {
            Ok(value) if Self::rename_succeeded(&value, dest, old, new) => Ok(()),
            Err(error @ EngineError::Rejected(_))
                if old == (true, true) && new == (false, false) =>
            {
                routes.assignments.remove(source_id);
                *state = Slot::Idle;
                Err(error)
            }
            _ => Err(EngineError::OutcomeUnknown),
        }
    }

    fn rename_succeeded(
        value: &Value,
        dest: &Project,
        old: (bool, bool),
        new: (bool, bool),
    ) -> bool {
        value["success"] == true
            && value["project_path"] == dest.path
            && value["name"] == dest.name
            && old == (false, false)
            && new == (true, true)
    }

    pub async fn delete_project(&self, id: &str) -> Result<Value, EngineError> {
        self.delete_checked(id, None).await
    }

    pub async fn delete_checked(
        &self,
        id: &str,
        closed_repository: Option<&str>,
    ) -> Result<Value, EngineError> {
        let storage = self.storage.as_ref().ok_or(EngineError::Invalid(
            "read-only project storage not configured",
        ))?;
        let _allocation = self.lifecycle()?;
        self.prepare_storage(management::StorageAccess::Exclusive)
            .await?;
        let target = self.storage_target(id, storage).await?;
        self.delete_target(&target, closed_repository).await
    }

    async fn delete_target(
        &self,
        target: &StorageTarget<'_>,
        closed_repository: Option<&str>,
    ) -> Result<Value, EngineError> {
        if let Some(expected) = closed_repository
            && (target.assigned.is_some()
                || target
                    .storage
                    .repository_identity(&target.record)
                    .as_deref()
                    != Some(expected))
        {
            return Err(EngineError::CallerRejected(
                "Project changed or is open".into(),
            ));
        }
        let index = match target.assigned {
            Some(index) => index,
            None => self.idle_storage_worker()?,
        };
        self.delete_candidate(target, index).await
    }
}
