use super::*;

impl ProjectPool {
    /// Read descriptor metadata from every configured worker. No project
    /// lease or native mutation; publish a catalog only after all agree.
    pub(crate) async fn probe_schemas(
        &self,
    ) -> Result<Vec<crate::engine::NativeSchema>, EngineError> {
        let mut probes = tokio::task::JoinSet::new();
        for worker in self.workers.iter() {
            if worker.engine.has_pending_operation()? {
                continue;
            }
            let engine = worker.engine.clone();
            probes.spawn(async move { engine.probe_schema().await });
        }
        if probes.is_empty() {
            return Err(EngineError::Rejected(
                "No verified Ghidra worker is available".into(),
            ));
        }
        let mut schemas = Vec::with_capacity(probes.len());
        while let Some(result) = probes.join_next().await {
            schemas.push(result.map_err(|_| EngineError::InvalidResponse)??);
        }
        Ok(schemas)
    }

    pub async fn connect(engines: Vec<Engine>) -> Result<Self, EngineError> {
        Self::connect_with_storage(engines, None).await
    }

    pub async fn connect_with_storage(
        engines: Vec<Engine>,
        storage: Option<ProjectStorage>,
    ) -> Result<Self, EngineError> {
        validate_engines(&engines)?;
        let pool = Self {
            coverage: Default::default(),
            recent: Default::default(),
            activity: Default::default(),
            saves: Default::default(),
            schedule: Default::default(),
            settings: Default::default(),
            workers: Arc::new(engines.into_iter().map(idle_worker).collect()),
            allocation: Arc::new(Mutex::new(())),
            storage,
            routes: Arc::new(Mutex::new(Routes {
                assignments: BTreeMap::new(),
                records: BTreeMap::new(),
            })),
        };
        pool.verify_idle_workers().await?;
        Ok(pool)
    }

    pub async fn quarantine_unconfirmed_workers(
        &self,
        indices: &[usize],
    ) -> Result<(), EngineError> {
        let _allocation = self.allocation.lock().await;
        for &index in indices {
            let worker = self
                .workers
                .get(index)
                .ok_or(EngineError::InvalidResponse)?;
            *worker.state.lock().await = Slot::Uncertain;
            eprintln!("Ghidra worker {index} quarantined: unconfirmed managed job");
        }
        Ok(())
    }

    pub(super) async fn idle_metadata(worker: &Worker) -> Result<Value, EngineError> {
        worker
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

    async fn check_storage_identity(&self, worker: &Worker) -> Result<(), EngineError> {
        if let Some(storage) = &self.storage {
            let info = worker
                .engine
                .request(NativeCall {
                    method: Method::GET,
                    path: "/get_storage_info",
                    query: &BTreeMap::new(),
                    body: None,
                    timeout: MANAGEMENT_TIMEOUT,
                })
                .await?;
            storage.matches_engine(&info)?;
        }
        Ok(())
    }

    async fn verified_idle_worker(&self, worker: &Worker) -> Result<(), EngineError> {
        let state = worker.state.lock().await;
        if *state != Slot::Idle {
            return Err(EngineError::CallerRejected(
                "Worker pool is not idle".into(),
            ));
        }
        let info = Self::idle_metadata(worker).await?;
        self.check_storage_identity(worker).await?;
        if info.get("has_project") != Some(&Value::Bool(false)) {
            return Err(EngineError::Rejected(
                "Existing engine session must be released before starting the direct router".into(),
            ));
        }
        Ok(())
    }

    async fn verify_idle_slot(&self, index: usize, worker: &Worker) -> Result<bool, EngineError> {
        if self.pending_worker_fenced(index, worker).await? {
            return Ok(false);
        }
        if let Err(error) = self.verified_idle_worker(worker).await {
            *worker.state.lock().await = Slot::Uncertain;
            eprintln!("Ghidra worker {index} failed idle verification; quarantining: {error}");
            return Ok(false);
        }
        Ok(true)
    }

    async fn verify_idle_workers(&self) -> Result<(), EngineError> {
        let _allocation = self.allocation.lock().await;
        let mut available = 0;
        for (index, worker) in self.workers.iter().enumerate() {
            available += usize::from(self.verify_idle_slot(index, worker).await?);
        }
        if available == 0 {
            eprintln!("No verified Ghidra worker is available; pool is quarantined");
        }
        Ok(())
    }

    async fn pending_worker_fenced(
        &self,
        index: usize,
        worker: &Worker,
    ) -> Result<bool, EngineError> {
        let Some(pending) = worker.engine.pending_diagnostic()? else {
            return Ok(false);
        };
        // A quarantine reserves the project, never a usable session. Legacy
        // records without an ID remain fenced without guessing from a name.
        if let Some(id) = pending["project_id"].as_str() {
            let mut routes = self.routes.lock().await;
            if routes.assignments.insert(id.into(), index).is_some() {
                return Err(EngineError::OutcomeUnknown);
            }
        }
        *worker.state.lock().await = Slot::Uncertain;
        eprintln!("Ghidra worker {index} quarantined: unresolved durable operation");
        Ok(true)
    }

    pub(super) async fn checked_read(
        worker: &Worker,
        state: &mut Slot,
        path: &str,
        query: &BTreeMap<String, String>,
    ) -> Result<Value, EngineError> {
        let previous = std::mem::replace(state, Slot::Uncertain);
        let result = worker
            .engine
            .request(NativeCall::get(path, query, MANAGEMENT_TIMEOUT))
            .await;
        if result.is_ok()
            || matches!(
                &result,
                Err(EngineError::Rejected(_)
                    | EngineError::CallerRejected(_)
                    | EngineError::Queue(_))
            )
        {
            *state = previous;
        }
        result
    }

    async fn fenced_inventory_busy(
        &self,
        index: usize,
        worker: &Worker,
    ) -> Result<bool, EngineError> {
        let assigned = self
            .routes
            .lock()
            .await
            .assignments
            .values()
            .any(|slot| *slot == index);
        let pending = worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)?
            .is_some();
        Ok(assigned || pending)
    }

    async fn fenced_probe(
        &self,
        index: usize,
        query: &BTreeMap<String, String>,
    ) -> Result<Option<Vec<Project>>, EngineError> {
        let worker = &self.workers[index];
        tokio::time::timeout(
            Duration::from_secs(5),
            worker
                .engine
                .idle_inventory(query, self.storage.as_ref(), Duration::from_secs(5)),
        )
        .await
        .map_err(|_| EngineError::OutcomeUnknown)?
    }

    async fn fenced_inventory(
        &self,
        index: usize,
        state: &mut Slot,
        query: &BTreeMap<String, String>,
    ) -> Result<Vec<Project>, EngineError> {
        let worker = &self.workers[index];
        if self.fenced_inventory_busy(index, worker).await? {
            *state = Slot::Uncertain;
            return Err(EngineError::OutcomeUnknown);
        }
        *state = Slot::IdleUnavailable;
        match self.fenced_probe(index, query).await? {
            Some(records) => {
                *state = Slot::Idle;
                Ok(records)
            }
            None => {
                *state = Slot::Uncertain;
                Err(EngineError::Rejected(
                    "An engine worker has an unknown session".into(),
                ))
            }
        }
    }

    pub(super) async fn inventory(
        &self,
        index: usize,
        state: &mut Slot,
        search_dir: &str,
    ) -> Result<Vec<Project>, EngineError> {
        let worker = &self.workers[index];
        let query = inventory_query(search_dir);
        if matches!(state, Slot::Idle | Slot::IdleUnavailable) && worker.engine.has_worker_fence() {
            return self.fenced_inventory(index, state, &query).await;
        }
        let _operation = matches!(*state, Slot::Active(_)).then(|| ProjectOperation::new(worker));
        let value = Self::checked_read(worker, state, "/list_projects", &query).await?;
        native_projects(value)
    }

    /// The configured root is checked against each worker during startup.
    /// No worker lock is awaited and no JVM is contacted for a panel list.
    #[cfg(test)]
    pub(crate) async fn panel_catalog(&self) -> Result<Value, EngineError> {
        self.panel_catalog_at(|| true).await
    }

    async fn scan_catalog(&self) -> Result<ProjectListing, EngineError> {
        let mut listing = ProjectListing::new();
        if let Some(storage) = self.storage.clone() {
            let scan = tokio::task::spawn_blocking(move || storage.catalog()).await;
            if let Ok(Ok((records, complete))) = scan {
                listing.complete = complete;
                listing.extend(records)?;
            }
        }
        Ok(listing)
    }

    fn mark_running(result: &mut Value) -> Result<(), EngineError> {
        for row in result["projects"]
            .as_array_mut()
            .ok_or(EngineError::InvalidResponse)?
        {
            let running = row["session"] == "busy";
            if running {
                row["session"] = if row["session_generation"].is_string() {
                    json!("active")
                } else {
                    json!("uncertain")
                };
            }
            row["running"] = json!(running);
        }
        Ok(())
    }

    fn reconcile_listing(
        routes: &mut Routes,
        listing: &mut ProjectListing,
    ) -> Result<(), EngineError> {
        if !listing.reached
            || routes
                .assignments
                .keys()
                .any(|id| !listing.records.contains_key(id))
        {
            listing.complete = false;
        }
        listing.reconcile(routes, "")
    }
    pub(crate) async fn panel_catalog_at(
        &self,
        current: impl FnOnce() -> bool,
    ) -> Result<Value, EngineError> {
        let mut listing = self.scan_catalog().await?;
        let mut routes = self.routes.lock().await;
        // A completed rename/delete advances the revision while holding this
        // same routes lock. Never reinsert a record from an older disk scan.
        if !current() {
            return Err(EngineError::CallerRejected(
                "Project catalog changed".into(),
            ));
        }
        Self::reconcile_listing(&mut routes, &mut listing)?;
        let mut result = self.project_listing_items(&routes, listing, "");
        drop(routes);
        Self::mark_running(&mut result)?;
        self.recent
            .annotate(&mut result, self.storage.clone())
            .await;
        self.add_save_statuses(&mut result).await;
        Ok(result)
    }

    fn index_worker(&self, index: usize) -> Result<&Worker, EngineError> {
        let worker = &self.workers[index];
        if worker.queued.load(Ordering::Acquire) > 0 || worker.releasing.try_lock().is_err() {
            return Err(EngineError::Queue("busy"));
        }
        Ok(worker)
    }

    /// Background observers yield to commands, jobs and administrative controls.
    pub(crate) async fn try_index_lease(&self, id: &str) -> Result<ProjectLease<'_>, EngineError> {
        let index = self.assigned_worker(id).await?;
        let worker = self.index_worker(index)?;
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::Queue("busy"))?;
        let project = Self::confirmed_lease_project(worker, &mut state, id)?;
        Ok(ProjectLease {
            _operation: ProjectOperation::new(worker),
            passive: true,
            pool: self,
            worker,
            features: None,
            state,
            project,
            index,
        })
    }

    async fn gather_projects(&self, search_dir: &str) -> Result<ProjectListing, EngineError> {
        let mut listing = ProjectListing::new();
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                listing.complete = false;
                continue;
            };
            if *state == Slot::Uncertain {
                listing.complete = false;
                continue;
            }
            match self.inventory(index, &mut state, search_dir).await {
                Ok(items) => listing.extend(items)?,
                Err(_) => listing.complete = false,
            }
        }
        Ok(listing)
    }

    fn project_session(&self, routes: &Routes, id: &str) -> (Option<usize>, &'static str) {
        let index = routes.assignments.get(id).copied();
        let session = match index {
            None => "available",
            Some(index) => match self.workers[index].state.try_lock() {
                Ok(state) if matches!(*state, Slot::Active(_)) => "active",
                Ok(_) => "uncertain",
                Err(_) => "busy",
            },
        };
        (index, session)
    }

    fn project_listing_items(
        &self,
        routes: &Routes,
        listing: ProjectListing,
        query: &str,
    ) -> Value {
        let needle = query.to_lowercase();
        let mut items = Vec::new();
        for (id, project) in listing.records {
            if !matches_project_query(&id, &project, &needle) {
                continue;
            }
            let (index, session) = self.project_session(routes, &id);
            items.push(json!({"project_id":id,"name":project.name,
                "path":project.path,"session":session,"worker_index":index,
                "session_generation":self.activity.generation(&id)}));
        }
        json!({"count":items.len(),"projects":items,
            "worker_count":self.workers.len(),"complete":listing.complete,
            "workers":self.worker_status(routes)})
    }

    pub async fn list_projects(&self, query: &str, search_dir: &str) -> Result<Value, EngineError> {
        let mut listing = self.gather_projects(search_dir).await?;
        let mut routes = self.routes.lock().await;
        listing.reconcile(&mut routes, search_dir)?;
        let mut result = self.project_listing_items(&routes, listing, query);
        drop(routes);
        self.recent
            .annotate(&mut result, self.storage.clone())
            .await;
        self.add_save_statuses(&mut result).await;
        Ok(result)
    }
}
