use super::*;

fn validate_private_runtime(config: &config::Config) -> anyhow::Result<()> {
    ensure!(
        config.exclusive_workers,
        "Explicit exclusive ownership of Java workers is required"
    );
    ensure!(
        !config.engine_token.is_empty() && !config.service_token.is_empty(),
        "Native private deployment requires engine and service tokens"
    );
    Ok(())
}

pub(super) fn validate_runtime(config: &config::Config) -> anyhow::Result<()> {
    ensure!(
        !config.worker_urls.is_empty(),
        "GHIDRA_MCP_WORKER_URLS is required"
    );
    ensure!(
        config.worker_urls.len() <= 64,
        "At most 64 configured workers are supported"
    );
    if !config.listen.ip().is_loopback() {
        validate_private_runtime(config)?;
    }
    Ok(())
}

fn configured_engines(config: &config::Config) -> anyhow::Result<Vec<Engine>> {
    let engines = config
        .worker_urls
        .iter()
        .map(|url| Engine::new(url, &config.engine_token, &config.trusted_hosts))
        .collect::<Result<Vec<_>, _>>()?;
    for (index, engine) in engines.iter().enumerate() {
        ensure!(
            !engines[..index]
                .iter()
                .any(|other| other.same_origin(engine)),
            "Duplicate native worker origins"
        );
    }
    Ok(engines)
}

fn configured_transfers() -> anyhow::Result<Option<Transfers>> {
    match std::env::var("SERVER_MOUNT_PATH") {
        Ok(root) => Ok(Some(Transfers::new(
            std::path::Path::new(&root),
            std::env::var("FILE_UPLOAD_MAX_BYTES")
                .unwrap_or_else(|_| "8589934592".into())
                .parse()?,
        )?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn configured_storage() -> anyhow::Result<Option<ProjectStorage>> {
    match std::env::var("GHIDRA_PROJECTS_ROOT") {
        Ok(root) => Ok(Some(ProjectStorage::new(std::path::Path::new(&root))?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn configured_supervisor() -> anyhow::Result<Option<Supervisor>> {
    match std::env::var("GHIDRA_WORKER_CONTROL_DIR") {
        Ok(root) => Ok(Some(Supervisor::new(std::path::Path::new(&root))?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn configured_session_settings() -> anyhow::Result<Option<SessionSettings>> {
    match std::env::var("GHIDRA_WORKER_CONTROL_DIR") {
        Ok(root) => Ok(Some(SessionSettings::open(
            std::path::Path::new(&root),
            std::env::var("GHIDRA_MCP_PROJECT_IDLE_TIMEOUT_SECONDS")
                .unwrap_or_else(|_| "900".into())
                .parse()?,
        )?)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn journal_root<'a>(jobs: Option<&'a str>, control: Option<&'a str>) -> anyhow::Result<&'a str> {
    jobs.or(control)
        .filter(|root| !root.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Ghidra job journal requires GHIDRA_MCP_JOB_ROOT or GHIDRA_WORKER_CONTROL_DIR"
            )
        })
}

fn configured_jobs(supervisor: Option<Supervisor>, allow_scripts: bool) -> anyhow::Result<Jobs> {
    let jobs = std::env::var("GHIDRA_MCP_JOB_ROOT");
    let jobs = match jobs {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let control = std::env::var("GHIDRA_WORKER_CONTROL_DIR").ok();
    let root = journal_root(jobs.as_deref(), control.as_deref())?;
    Ok(Jobs::open(
        std::path::Path::new(root),
        supervisor,
        allow_scripts,
    )?)
}

fn fenced_engines(
    engines: Vec<Engine>,
    supervisor: Option<&Supervisor>,
) -> anyhow::Result<Vec<Engine>> {
    match supervisor {
        None => Ok(engines),
        Some(supervisor) => engines
            .into_iter()
            .enumerate()
            .map(|(index, engine)| engine.with_worker_fence(supervisor.clone(), index))
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into),
    }
}

fn recovery_index(config: &config::Config) -> anyhow::Result<Option<usize>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Ok(None);
    }
    ensure!(
        args.len() == 3 && args[0] == "--recover-worker" && args[2] == "--discard-unsaved",
        "Usage: briareus-ghidra --recover-worker INDEX --discard-unsaved"
    );
    ensure!(
        config.exclusive_workers,
        "Offline recovery requires explicit exclusive worker ownership"
    );
    Ok(Some(args[1].parse()?))
}

pub(super) async fn recover_if_requested(
    config: &config::Config,
    engines: &[Engine],
    jobs: &Jobs,
) -> anyhow::Result<bool> {
    let Some(index) = recovery_index(config)? else {
        return Ok(false);
    };
    let engine = engines
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("unknown worker index"))?;
    let result = engine.recover_offline(Duration::from_secs(60)).await?;
    jobs.reconcile_worker(index)?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(true)
}

fn verify_ready(engines: &[Engine], jobs: &Jobs) -> anyhow::Result<()> {
    let mut available = 0;
    for (index, engine) in engines.iter().enumerate() {
        if engine.has_pending_operation()? {
            eprintln!("Ghidra worker {index} has an unresolved durable operation; quarantining");
            continue;
        }
        match engine.ensure_worker_ready() {
            Ok(()) => available += 1,
            Err(error) => {
                eprintln!("Ghidra worker {index} is not ready; isolating: {error}");
            }
        }
    }
    if available == 0 {
        eprintln!("Ghidra has no verified workers; analysis is unavailable until recovery");
    }
    jobs.reconcile_restart()?;
    Ok(())
}

fn validate_owner_services(
    config: &config::Config,
    supervisor: Option<&Supervisor>,
) -> anyhow::Result<()> {
    ensure!(
        config.listen.ip().is_loopback() || supervisor.is_some(),
        "Native private deployment requires persistent worker control storage"
    );
    Ok(())
}

// The service must own its journal before advertising any tools.
pub(super) struct OwnerServices {
    pub(super) engines: Vec<Engine>,
    transfers: Option<Transfers>,
    storage: Option<ProjectStorage>,
    supervisor: Option<Supervisor>,
    settings: Option<SessionSettings>,
    pub(super) jobs: Jobs,
}

impl OwnerServices {
    pub(super) fn open(config: &config::Config) -> anyhow::Result<Self> {
        let engines = configured_engines(config)?;
        let transfers = configured_transfers()?;
        let storage = configured_storage()?;
        let supervisor = configured_supervisor()?;
        let settings = configured_session_settings()?;
        let jobs = configured_jobs(supervisor.clone(), config.allow_scripts)?;
        validate_owner_services(config, supervisor.as_ref())?;
        let engines = fenced_engines(engines, supervisor.as_ref())?;
        Ok(Self {
            engines,
            transfers,
            storage,
            supervisor,
            settings,
            jobs,
        })
    }

    fn catalog_runtime(&self, scripts: bool) -> CatalogRuntime {
        CatalogRuntime {
            transfers: self.transfers.is_some(),
            storage: self.storage.is_some(),
            management: true,
            supervisor: self.supervisor.is_some(),
            session_settings: self.settings.is_some(),
            jobs: true,
            scripts,
        }
    }

    fn into_handler(
        self,
        projects: ProjectPool,
        catalog: LiveCatalog,
        telemetry: Telemetry,
    ) -> Ghidra {
        Ghidra {
            catalog,
            projects,
            transfers: self.transfers,
            supervisor: self.supervisor,
            session_settings: self.settings,
            jobs: Some(self.jobs),
            telemetry,
            user_guidance: None,
        }
    }

    async fn lifecycle(
        &self,
        projects: &ProjectPool,
        telemetry: &Telemetry,
    ) -> anyhow::Result<IdleLifecycle> {
        IdleLifecycle::new(
            projects.clone(),
            telemetry.clone(),
            self.settings.as_ref(),
            Some(self.jobs.clone()),
        )
        .await
    }

    async fn recovery_pool(&self) -> anyhow::Result<ProjectPool> {
        let projects =
            ProjectPool::connect_with_storage(self.engines.clone(), self.storage.clone()).await?;
        projects
            .quarantine_unconfirmed_workers(&self.jobs.unresolved_worker_indices()?)
            .await?;
        Ok(projects)
    }

    pub(super) async fn start(self, config: config::Config) -> anyhow::Result<ReadyService> {
        verify_ready(&self.engines, &self.jobs)?;
        let catalog =
            agreed_catalog(&self.engines, self.catalog_runtime(config.allow_scripts)).await?;
        let projects = self.recovery_pool().await?;
        let telemetry = start_telemetry(&config).await?;
        self.jobs.start_queue(&projects, telemetry.clone())?;
        let lifecycle = self.lifecycle(&projects, &telemetry).await?;
        let mut handler = self.into_handler(projects, catalog, telemetry);
        let guidance = configure_guidance(&mut handler, &config.discovery.environment).await?;
        let reads = handler.administration_router(&config.discovery)?;
        let mut ready = ReadyService::new(config, handler, lifecycle, reads);
        if let Some(admin) = guidance {
            ready.app = ready
                .app
                .merge(admin.router("/internal/ghidra/v1/guidance"));
        }
        Ok(ready)
    }
}

#[cfg(test)]
mod tests {
    use super::journal_root;

    #[test]
    fn journal_required_even_for_loopback_without_scripts() {
        assert!(journal_root(None, None).is_err());
        assert!(journal_root(None, Some(" ")).is_err());
        assert!(journal_root(Some(""), Some("/control")).is_err());
    }

    #[test]
    fn journal_override_precedes_supervisor_storage() {
        assert_eq!(journal_root(None, Some("/control")).unwrap(), "/control");
        assert_eq!(
            journal_root(Some("/jobs"), Some("/control")).unwrap(),
            "/jobs"
        );
        assert_eq!(journal_root(Some("/jobs"), None).unwrap(), "/jobs");
    }
}
