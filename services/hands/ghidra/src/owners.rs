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

fn configured_jobs(
    supervisor: Option<Supervisor>,
    allow_scripts: bool,
) -> anyhow::Result<Option<Jobs>> {
    let jobs_root = std::env::var("GHIDRA_MCP_JOB_ROOT")
        .ok()
        .or_else(|| std::env::var("GHIDRA_WORKER_CONTROL_DIR").ok());
    jobs_root
        .map(|root| {
            Jobs::open(
                std::path::Path::new(&root),
                supervisor.clone(),
                allow_scripts,
            )
        })
        .transpose()
        .map_err(Into::into)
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
    jobs: Option<&Jobs>,
) -> anyhow::Result<bool> {
    let Some(index) = recovery_index(config)? else {
        return Ok(false);
    };
    let engine = engines
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("unknown worker index"))?;
    let result = engine.recover_offline(Duration::from_secs(60)).await?;
    if let Some(jobs) = jobs {
        jobs.reconcile_worker(index)?;
    }
    println!("{}", serde_json::to_string(&result)?);
    Ok(true)
}

fn verify_ready(engines: &[Engine], jobs: Option<&Jobs>) -> anyhow::Result<()> {
    let mut available = 0;
    for (index, engine) in engines.iter().enumerate() {
        if engine.has_pending_operation()? {
            eprintln!("Ghidra worker {index} has an unresolved durable operation; quarantining");
            continue;
        }
        engine.ensure_worker_ready()?;
        available += 1;
    }
    ensure!(available > 0, "No verified Ghidra worker is available");
    if let Some(jobs) = jobs {
        jobs.reconcile_restart()?;
    }
    Ok(())
}

fn validate_owner_services(
    config: &config::Config,
    supervisor: Option<&Supervisor>,
    jobs: Option<&Jobs>,
) -> anyhow::Result<()> {
    ensure!(
        config.listen.ip().is_loopback() || supervisor.is_some(),
        "Native private deployment requires persistent worker control storage"
    );
    ensure!(
        !config.allow_scripts || jobs.is_some(),
        "Managed script execution requires durable job storage"
    );
    Ok(())
}

// This is an ownership boundary, not a second runtime service: each
// configured owner remains independently optional and is never Panel-backed.
pub(super) struct OwnerServices {
    pub(super) engines: Vec<Engine>,
    transfers: Option<Transfers>,
    storage: Option<ProjectStorage>,
    supervisor: Option<Supervisor>,
    settings: Option<SessionSettings>,
    pub(super) jobs: Option<Jobs>,
}

impl OwnerServices {
    pub(super) fn open(config: &config::Config) -> anyhow::Result<Self> {
        let engines = configured_engines(config)?;
        let transfers = configured_transfers()?;
        let storage = configured_storage()?;
        let supervisor = configured_supervisor()?;
        let settings = configured_session_settings()?;
        let jobs = configured_jobs(supervisor.clone(), config.allow_scripts)?;
        validate_owner_services(config, supervisor.as_ref(), jobs.as_ref())?;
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
            jobs: self.jobs.is_some(),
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
            jobs: self.jobs,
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
            self.jobs.clone(),
        )
        .await
    }

    fn start_queue(&self, projects: &ProjectPool, telemetry: &Telemetry) -> anyhow::Result<()> {
        if let Some(jobs) = &self.jobs {
            jobs.start_queue(projects, telemetry.clone())?;
        }
        Ok(())
    }

    pub(super) async fn start(self, config: config::Config) -> anyhow::Result<ReadyService> {
        verify_ready(&self.engines, self.jobs.as_ref())?;
        let catalog =
            agreed_catalog(&self.engines, self.catalog_runtime(config.allow_scripts)).await?;
        let projects =
            ProjectPool::connect_with_storage(self.engines.clone(), self.storage.clone()).await?;
        let telemetry = start_telemetry(&config).await?;
        self.start_queue(&projects, &telemetry)?;
        let lifecycle = self.lifecycle(&projects, &telemetry).await?;
        let mut handler = self.into_handler(projects, catalog, telemetry);
        let guidance = configure_guidance(&mut handler, &config.discovery.environment).await?;
        let mut ready = ReadyService::new(config, handler, lifecycle);
        if let Some(admin) = guidance {
            ready.app = ready
                .app
                .merge(admin.router("/internal/ghidra/v1/guidance"));
        }
        Ok(ready)
    }
}
