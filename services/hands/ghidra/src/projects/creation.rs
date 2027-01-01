use super::*;

impl ProjectPool {
    async fn created_response(
        worker: &Worker,
        target: &CreateTarget<'_>,
        result: &Value,
    ) -> Result<(), EngineError> {
        let info = Self::idle_metadata(worker).await?;
        if result["success"] != true
            || result["project_path"].as_str() != Some(&target.record.path)
            || info["has_project"] != true
            || info["project_name"].as_str() != Some(target.name)
            || target.storage.presence(&target.record)? != (true, true)
        {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn reject_create(
        &self,
        worker: &Worker,
        state: &mut Slot,
        target: &CreateTarget<'_>,
        error: EngineError,
    ) -> Result<Value, EngineError> {
        if matches!(error, EngineError::Queue(_))
            || (Self::native_idle(worker).await?
                && target.storage.presence(&target.record)? == (false, false))
        {
            let mut routes = self.routes.lock().await;
            routes.assignments.remove(&target.id);
            worker.engine.bind_project(None);
            routes.records.remove(&target.id);
            *state = Slot::Idle;
        }
        Err(error)
    }

    async fn send_create(
        &self,
        worker: &Worker,
        state: &mut Slot,
        target: &CreateTarget<'_>,
    ) -> Result<Value, EngineError> {
        let body = target.request()?;
        match Self::management_post(worker, "/create_project", &body).await {
            Err(
                error @ (EngineError::Rejected(_)
                | EngineError::CallerRejected(_)
                | EngineError::Queue(_)),
            ) => self.reject_create(worker, state, target, error).await,
            result => result,
        }
    }

    async fn create_candidate(
        &self,
        worker: &Worker,
        index: usize,
        state: &mut Slot,
        target: &CreateTarget<'_>,
    ) -> Result<Value, EngineError> {
        if !Self::native_idle(worker).await? {
            *state = Slot::Uncertain;
            return Err(EngineError::OutcomeUnknown);
        }
        target.canonical_parent()?;
        target.storage.require_absent(&target.record)?;
        *state = Slot::Uncertain;
        self.reserve_create(index, target).await;
        let result = self.send_create(worker, state, target).await?;
        Self::created_response(worker, target, &result).await?;
        *state = Slot::Active(target.record.clone());
        touch_worker(worker);
        self.activity.opened(&target.id);
        self.overview_changed();
        self.recent.used(&target.id);
        Ok(target.receipt(index))
    }

    async fn reserve_create(&self, index: usize, target: &CreateTarget<'_>) {
        let mut routes = self.routes.lock().await;
        self.workers[index].rebind();
        self.workers[index].engine.bind_project(Some(&target.id));
        routes.assignments.insert(target.id.clone(), index);
        routes
            .records
            .insert(target.id.clone(), target.record.clone());
    }

    async fn choose_create_worker(&self, target: &CreateTarget<'_>) -> Result<Value, EngineError> {
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                continue;
            };
            if *state != Slot::Idle || !worker.enabled.load(Ordering::Acquire) {
                continue;
            }
            return self
                .create_candidate(worker, index, &mut state, target)
                .await;
        }
        Err(EngineError::Rejected("No idle eligible worker".into()))
    }

    pub async fn create_project(&self, name: &str, parent: &str) -> Result<Value, EngineError> {
        let storage = self.storage.as_ref().ok_or(EngineError::Invalid(
            "read-only project storage not configured",
        ))?;
        let _allocation = self.lifecycle()?;
        self.check_project_limit().await?;
        self.prepare_storage(management::StorageAccess::Exclusive)
            .await?;
        let record = storage.destination(name, parent)?;
        storage.require_absent(&record)?;
        let id = record.id()?;
        self.choose_create_worker(&CreateTarget {
            storage,
            record,
            id,
            name,
        })
        .await
    }
}
