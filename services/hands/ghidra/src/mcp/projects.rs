use super::*;

fn search_limit(args: &Arguments) -> Result<usize, EngineError> {
    match args.get("limit") {
        None => Ok(15),
        Some(value) => Ok(value
            .as_u64()
            .ok_or(EngineError::Invalid("limit"))?
            .clamp(1, 100) as usize),
    }
}

impl Ghidra {
    fn read_script_tool(
        transfers: &Transfers,
        id: &str,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "script_name"])?;
        let source = transfers.read_script(id, string_arg(args, "script_name", true)?)?;
        Ok(serde_json::json!({"project_id":id,
            "script_name":source.identity.script_name,
            "source_sha256":source.identity.source_sha256,"code":source.code}))
    }

    fn install_script_tool(
        transfers: &Transfers,
        id: &str,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "script_name", "source_sha256"])?;
        transfers.install_script(
            id,
            string_arg(args, "script_name", true)?,
            string_arg(args, "source_sha256", true)?,
        )
    }

    async fn stored_script_tool(
        &self,
        transfers: &Transfers,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        let jobs = self
            .jobs
            .as_ref()
            .ok_or(EngineError::Invalid("managed jobs not configured"))?;
        let decoded = serde_json::from_value(Value::Object(args))
            .map_err(|_| EngineError::Invalid("invalid stored script job arguments"))?;
        jobs.start_stored_script(&self.projects, decoded, transfers)
            .await
    }

    pub(super) async fn script_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        let transfers = self
            .transfers
            .as_ref()
            .ok_or(EngineError::Invalid("workspace not configured"))?;
        let id = string_arg(&args, "project_id", true)?;
        self.projects.session_info(id).await?;
        match kind {
            LocalTool::ListScripts => {
                local_args(&args, &["project_id", "filter"])?;
                transfers.list_scripts(id, string_arg(&args, "filter", false)?)
            }
            LocalTool::ReadScript => Self::read_script_tool(transfers, id, &args),
            LocalTool::InstallScript => Self::install_script_tool(transfers, id, &args),
            _ => self.stored_script_tool(transfers, args).await,
        }
    }

    fn catalog_misc(
        kind: LocalTool,
        args: &Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ListToolGroups => {
                local_args(args, &[])?;
                Ok(catalog.groups())
            }
            LocalTool::LoadToolGroup => {
                local_args(args, &["group"])?;
                catalog.load_group(string_arg(args, "group", true)?)
            }
            LocalTool::SearchTools => Self::search_tools(catalog, args),
            _ => {
                local_args(args, &["tools"])?;
                Ok(catalog.check(string_arg(args, "tools", true)?))
            }
        }
    }

    fn search_tools(catalog: &Catalog, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["query", "limit"])?;
        Ok(catalog.search(string_arg(args, "query", false)?, search_limit(args)?))
    }

    fn settings_misc(&self, kind: LocalTool, args: &Arguments) -> Result<Value, EngineError> {
        let settings = self
            .session_settings
            .as_ref()
            .ok_or(EngineError::Invalid("session settings not configured"))?;
        if kind == LocalTool::SessionSettings {
            local_args(args, &[])?;
            settings.get()
        } else {
            local_args(args, &["idle_timeout_seconds"])?;
            settings.set(
                args.get("idle_timeout_seconds")
                    .and_then(Value::as_f64)
                    .ok_or(EngineError::Invalid("idle_timeout_seconds"))?,
            )
        }
    }

    pub(super) fn guard<'a>(
        args: &'a Arguments,
        name: &str,
    ) -> Result<Option<&'a str>, EngineError> {
        args.contains_key(name)
            .then(|| string_arg(args, name, true))
            .transpose()
    }

    async fn release_owned_project(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "close_project", "session_generation"])?;
        let generation = Self::guard(args, "session_generation")?;
        if !bool_arg(args, "close_project", Some(true))? {
            return Err(EngineError::Invalid(
                "cannot release ownership while the native project remains open",
            ));
        }
        let id = string_arg(args, "project_id", true)?;
        let _reservation = match &self.jobs {
            Some(jobs) => Some(
                jobs.reserve_idle_close(id)?
                    .ok_or_else(|| EngineError::CallerRejected("Project is busy".into()))?,
            ),
            None => None,
        };
        self.projects.release_checked(id, generation).await
    }

    async fn project_mutation_misc(
        &self,
        kind: LocalTool,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::CreateProject => self.create_project_misc(args).await,
            LocalTool::RenameProject => self.rename_project_misc(args).await,
            LocalTool::DeleteProject => {
                local_args(args, &["project_id", "closed_repository"])?;
                let expected = Self::guard(args, "closed_repository")?;
                self.projects
                    .delete_checked(string_arg(args, "project_id", true)?, expected)
                    .await
            }
            _ => self.release_owned_project(args).await,
        }
    }

    async fn create_project_misc(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["name", "parent_dir"])?;
        self.projects
            .create_project(
                string_arg(args, "name", true)?,
                string_arg(args, "parent_dir", false)?,
            )
            .await
    }

    async fn rename_project_misc(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "new_name"])?;
        self.projects
            .rename_project(
                string_arg(args, "project_id", true)?,
                string_arg(args, "new_name", true)?,
            )
            .await
    }

    async fn list_project_queues(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["query", "search_dir"])?;
        let mut result = self
            .projects
            .list_projects(
                string_arg(args, "query", false)?,
                string_arg(args, "search_dir", false)?,
            )
            .await?;
        if let Some(j) = &self.jobs {
            result["queue_revision"] = j.queue_revision();
            j.add_waiters(&mut result)?;
        }

        Ok(result)
    }
    async fn project_query_misc(
        &self,
        kind: LocalTool,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        if kind == LocalTool::ListProjects {
            return self.list_project_queues(args).await;
        }
        local_args(args, &["project_id"])?;
        let id = string_arg(args, "project_id", true)?;
        match kind {
            LocalTool::OpenProject => self.projects.open_project(id).await,
            LocalTool::CloseProject => self.projects.close_project(id).await,
            _ => self.projects.session_info(id).await,
        }
    }

    fn admit_enabled_worker(&self, index: usize, enabled: bool) -> Result<(), EngineError> {
        if enabled
            && let Some(supervisor) = &self.supervisor
            && supervisor.stopped(index)?
        {
            return Err(EngineError::Invalid(
                "worker is physically stopped; call start_worker",
            ));
        }
        Ok(())
    }

    async fn set_worker_policy(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["worker_index", "enabled", "close_project"])?;
        let index = worker_index(args)?;
        let enabled = bool_arg(args, "enabled", None)?;
        self.admit_enabled_worker(index, enabled)?;
        self.projects
            .set_worker_enabled(
                index,
                crate::projects::WorkerPolicy {
                    enabled,
                    close: bool_arg(args, "close_project", Some(true))?,
                },
            )
            .await
    }

    async fn clear_worker_policy(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["worker_index"])?;
        let status = self.projects.workers().await;
        let worker = status["workers"]
            .get(worker_index(args)?)
            .cloned()
            .ok_or(EngineError::Invalid("worker_index"))?;
        let direct = self.projects.clear_waiters(worker_index(args)?)?;
        let managed = match (&self.jobs, worker["project_id"].as_str()) {
            (Some(j), Some(id)) => j.cancel_waiting(id)?,
            _ => 0,
        };
        let native = self
            .projects
            .cancel_pending_native(worker_index(args)?)
            .await?;
        Ok(cleared_worker_queue(worker, direct + managed + native))
    }

    async fn worker_policy_misc(
        &self,
        kind: LocalTool,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        if kind == LocalTool::SetWorkerEnabled {
            self.set_worker_policy(args).await
        } else {
            self.clear_worker_policy(args).await
        }
    }

    async fn action_misc(&self, kind: LocalTool, args: &Arguments) -> Result<Value, EngineError> {
        match kind {
            LocalTool::CreateProject
            | LocalTool::DeleteProject
            | LocalTool::RenameProject
            | LocalTool::ReleaseSession => self.project_mutation_misc(kind, args).await,
            LocalTool::ListProjects
            | LocalTool::OpenProject
            | LocalTool::CloseProject
            | LocalTool::SessionInfo => self.project_query_misc(kind, args).await,
            LocalTool::SetWorkerEnabled | LocalTool::ClearWorkerQueue => {
                self.worker_policy_misc(kind, args).await
            }
            _ => Err(EngineError::Invalid("unknown local tool")),
        }
    }

    pub(super) async fn misc_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ListToolGroups
            | LocalTool::LoadToolGroup
            | LocalTool::SearchTools
            | LocalTool::CheckTools => Self::catalog_misc(kind, &args, catalog),
            LocalTool::SessionSettings | LocalTool::SetIdleTimeout => {
                self.settings_misc(kind, &args)
            }
            _ => self.action_misc(kind, &args).await,
        }
    }
}
