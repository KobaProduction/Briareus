use super::*;

fn parse_job_capacity(args: &Arguments) -> Result<crate::job_capacity::Limits, EngineError> {
    local_args(
        args,
        &[
            "retained_record_limit",
            "identity_limit",
            "retained_output_budget_limit_bytes",
        ],
    )?;
    Ok(crate::job_capacity::Limits {
        retained: optional_job_retained(args)?,
        identities: capacity_integer(args, "identity_limit")?,
        output_bytes: capacity_integer(args, "retained_output_budget_limit_bytes")?,
    })
}

fn optional_job_retained(args: &Arguments) -> Result<Option<usize>, EngineError> {
    match args.get("retained_record_limit") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => capacity_integer(args, "retained_record_limit").map(Some),
    }
}

fn capacity_integer(args: &Arguments, key: &str) -> Result<usize, EngineError> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(EngineError::Invalid("job capacity integer"))
}

const MANAGED_NATIVE_OPTIONS: &[&str] = &[
    "recover_direct_calls",
    "recover_functions",
    "apply_uefi_types",
    "discover_uefi_guids",
    "propagate_uefi_tables",
    "link_guid_candidates",
    "link_service_evidence",
    "repair_compact_pe_mappings",
];

fn managed_schema_has(catalog: &Catalog, field: &str) -> bool {
    catalog
        .get("start_project_analysis_job")
        .and_then(|entry| entry.tool.input_schema.get("properties"))
        .and_then(Value::as_object)
        .is_some_and(|properties| properties.contains_key(field))
}

// Only the managed, digest-checked firmware scope opts into defaults. Keep
// serde defaults unchanged for ordinary sweeps and historical journal records.
fn firmware_defaults(
    job: &mut ProjectAnalysisJob,
    args: &Arguments,
    saved: Option<&ProjectAnalysisJob>,
    available: impl Fn(&str) -> bool,
) {
    if job.firmware_workspace_path.is_none() || job.firmware_sha256.is_none() {
        return;
    }
    let enabled = |field: &str, prior: fn(&ProjectAnalysisJob) -> bool, prerequisite: bool| {
        args.get(field)
            .and_then(Value::as_bool)
            .unwrap_or_else(|| saved.map_or_else(|| prerequisite && available(field), prior))
    };
    apply_uefi_defaults(job, &enabled);
    apply_link_defaults(job, &enabled);
}

fn apply_uefi_defaults(
    job: &mut ProjectAnalysisJob,
    enabled: &impl Fn(&str, fn(&ProjectAnalysisJob) -> bool, bool) -> bool,
) {
    job.apply_uefi_types = enabled("apply_uefi_types", |s| s.apply_uefi_types, true);
    job.propagate_uefi_tables = enabled(
        "propagate_uefi_tables",
        |s| s.propagate_uefi_tables,
        job.apply_uefi_types,
    );
    job.discover_uefi_guids = enabled(
        "discover_uefi_guids",
        |s| s.discover_uefi_guids,
        job.apply_uefi_types,
    );
}

fn apply_link_defaults(
    job: &mut ProjectAnalysisJob,
    enabled: &impl Fn(&str, fn(&ProjectAnalysisJob) -> bool, bool) -> bool,
) {
    job.link_guid_candidates = enabled("link_guid_candidates", |s| s.link_guid_candidates, true);
    job.link_service_evidence = enabled(
        "link_service_evidence",
        |s| s.link_service_evidence,
        job.link_guid_candidates,
    );
}

fn verify_managed_options(catalog: &Catalog, args: &Arguments) -> Result<(), EngineError> {
    for field in MANAGED_NATIVE_OPTIONS {
        if args.get(*field).and_then(Value::as_bool) == Some(true)
            && !managed_schema_has(catalog, field)
        {
            return Err(EngineError::Invalid(
                "Requested native analysis capability is unavailable",
            ));
        }
    }
    Ok(())
}

fn verify_managed_firmware(catalog: &Catalog, args: &Arguments) -> Result<(), EngineError> {
    if (args.contains_key("firmware_workspace_path") || args.contains_key("firmware_sha256"))
        && catalog.get("import_workspace_firmware_section").is_none()
    {
        return Err(EngineError::Invalid(
            "Managed firmware import is unavailable",
        ));
    }
    if args.contains_key("firmware_existing_folder")
        && !managed_schema_has(catalog, "firmware_existing_folder")
    {
        return Err(EngineError::Invalid(
            "Managed existing firmware binding is unavailable",
        ));
    }
    Ok(())
}

fn decode_managed<T: serde::de::DeserializeOwned>(args: Arguments) -> Result<T, EngineError> {
    serde_json::from_value(Value::Object(args))
        .map_err(|_| EngineError::Invalid("invalid managed job arguments"))
}

fn managed_integer(args: &Arguments, name: &str, default: usize) -> Result<usize, EngineError> {
    match args.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(EngineError::Invalid("invalid job cursor or size")),
    }
}

fn existing_managed_result(
    jobs: &crate::jobs::Jobs,
    kind: LocalTool,
    args: &Arguments,
) -> Result<Value, EngineError> {
    if matches!(kind, LocalTool::JobStatus | LocalTool::JobCancel) {
        local_args(args, &["job_id"])?;
        let id = string_arg(args, "job_id", true)?;
        return if kind == LocalTool::JobStatus {
            jobs.status(id)
        } else {
            jobs.cancel(id)
        };
    }
    local_args(args, &["job_id", "cursor", "max_bytes"])?;
    jobs.read(
        string_arg(args, "job_id", true)?,
        managed_integer(args, "cursor", 0)?,
        managed_integer(args, "max_bytes", 65536)?,
    )
}

fn job_list_number(args: &Arguments, name: &str, default: usize) -> Result<usize, EngineError> {
    match args.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(EngineError::Invalid("invalid job list pagination")),
    }
}

async fn job_list(
    jobs: &crate::jobs::Jobs,
    args: &Arguments,
    pool: &crate::projects::ProjectPool,
) -> Result<Value, EngineError> {
    local_args(args, &["project_id", "offset", "limit", "compact"])?;
    let project = string_arg(args, "project_id", true)?;
    let compact = bool_arg(args, "compact", Some(false))?;
    let repository = if compact {
        pool.repository_identity(project).await
    } else {
        None
    };
    let page = (
        job_list_number(args, "offset", 0)?,
        job_list_number(args, "limit", 50)?,
    );
    jobs.list_view(project, page, compact, repository.as_deref())
}

fn job_discard(jobs: &crate::jobs::Jobs, args: &Arguments) -> Result<Value, EngineError> {
    local_args(args, &["job_id", "output_sha256"])?;
    jobs.discard_output(
        string_arg(args, "job_id", true)?,
        args.get("output_sha256")
            .and_then(Value::as_str)
            .ok_or(EngineError::Invalid("output_sha256"))?,
    )
}

impl Ghidra {
    async fn start_managed_analysis(
        &self,
        jobs: &crate::jobs::Jobs,
        args: Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        verify_managed_options(catalog, &args)?;
        verify_managed_firmware(catalog, &args)?;
        let mut args = args;
        let generation = Self::guard(&args, "session_generation")?.map(String::from);
        args.remove("session_generation");
        let mut job: ProjectAnalysisJob = decode_managed(args.clone())?;
        if job.firmware_workspace_path.is_some() && job.firmware_sha256.is_some() {
            let saved = jobs.saved_firmware_plan(&job)?;
            firmware_defaults(&mut job, &args, saved.as_ref(), |field| {
                managed_schema_has(catalog, field)
            });
        }
        jobs.start_analysis_in_session(&self.projects, job, self.transfers.clone(), generation)
            .await
    }

    fn require_managed_jobs(&self) -> Result<&crate::jobs::Jobs, EngineError> {
        self.jobs
            .as_ref()
            .ok_or(EngineError::Invalid("managed jobs not configured"))
    }

    async fn start_managed_copy(
        &self,
        jobs: &crate::jobs::Jobs,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        let transfers = self
            .transfers
            .clone()
            .ok_or(EngineError::Invalid("workspace transfer not configured"))?;
        jobs.start_cross_project_copy(&self.projects, decode_managed(args)?, transfers)
            .await
    }

    async fn managed_status(
        &self,
        jobs: &crate::jobs::Jobs,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        let mut status = existing_managed_result(jobs, LocalTool::JobStatus, args)?;
        self.projects.attach_native_status(&mut status).await;
        Ok(status)
    }
    pub(super) async fn managed_job_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        let jobs = self.require_managed_jobs()?;
        match kind {
            LocalTool::StartScriptJob => {
                jobs.start_script(&self.projects, decode_managed(args)?)
                    .await
            }
            LocalTool::StartBehaviorJob => {
                jobs.start_behavior(&self.projects, decode_managed(args)?)
                    .await
            }
            LocalTool::StartProjectAnalysisJob => {
                self.start_managed_analysis(jobs, args, catalog).await
            }
            LocalTool::StartCrossProjectCopyJob => self.start_managed_copy(jobs, args).await,
            LocalTool::JobStatus => self.managed_status(jobs, &args).await,
            _ => existing_managed_result(jobs, kind, &args),
        }
    }

    fn firmware_closure_tool(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "job_id", "roots"])?;
        let project = string_arg(args, "project_id", true)?;
        let job = string_arg(args, "job_id", true)?;
        let roots: Vec<String> = serde_json::from_value(
            args.get("roots")
                .cloned()
                .ok_or(EngineError::Invalid("roots required"))?,
        )
        .map_err(|_| EngineError::Invalid("roots must be an array of exact program paths"))?;
        self.jobs
            .as_ref()
            .ok_or(EngineError::Invalid("managed jobs not configured"))?
            .firmware_dependency_closure(project, job, &roots)
    }

    async fn verify_analysis_tool(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "job_id"])?;
        let project = string_arg(args, "project_id", true)?;
        let job = string_arg(args, "job_id", true)?;
        let transfers = self
            .transfers
            .as_ref()
            .ok_or(EngineError::Invalid("workspace not configured"))?;
        let jobs = self
            .jobs
            .as_ref()
            .ok_or(EngineError::Invalid("managed jobs not configured"))?;
        jobs.verify_project_analysis(project, job, transfers).await
    }

    fn set_job_capacity(&self, args: &Arguments) -> Result<Value, EngineError> {
        self.require_managed_jobs()?
            .set_capacity_settings(parse_job_capacity(args)?)
    }

    async fn job_records(&self, kind: LocalTool, args: &Arguments) -> Result<Value, EngineError> {
        let jobs = self.require_managed_jobs()?;
        match kind {
            LocalTool::JobList => job_list(jobs, args, &self.projects).await,
            LocalTool::JobDiscardOutput => job_discard(jobs, args),
            _ => Err(EngineError::Invalid("unknown job record operation")),
        }
    }

    pub(super) async fn job_management_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::FirmwareDependencyClosure => self.firmware_closure_tool(&args),
            LocalTool::VerifyProjectAnalysisJob => self.verify_analysis_tool(&args).await,
            LocalTool::JobCapacitySettings => {
                local_args(&args, &[])?;
                self.require_managed_jobs()?.capacity_settings()
            }
            LocalTool::SetJobCapacity => self.set_job_capacity(&args),
            LocalTool::JobList | LocalTool::JobDiscardOutput => self.job_records(kind, &args).await,
            _ => Err(EngineError::Invalid("unknown managed job tool")),
        }
    }
}
#[cfg(test)]
mod firmware_defaults_tests {
    use super::*;
    use serde_json::json;

    fn plan(
        mut fields: Value,
        prior: Option<&ProjectAnalysisJob>,
        unavailable: &[&str],
    ) -> ProjectAnalysisJob {
        fields["job_id"] = json!(uuid::Uuid::new_v4().to_string());
        fields["project_id"] = json!("test-firmware");
        let mut job: ProjectAnalysisJob = serde_json::from_value(fields.clone()).unwrap();
        firmware_defaults(&mut job, fields.as_object().unwrap(), prior, |key| {
            !unavailable.contains(&key)
        });
        job
    }

    fn firmware() -> Value {
        json!({"firmware_workspace_path":"image.fv","firmware_sha256":"a".repeat(64)})
    }

    fn assert_managed_defaults(job: &ProjectAnalysisJob) {
        assert!(job.apply_uefi_types && job.propagate_uefi_tables && job.discover_uefi_guids);
        assert!(job.link_guid_candidates && job.link_service_evidence);
        assert!(!job.export_c && !job.reanalyze && !job.repair_compact_pe_mappings);
    }

    fn assert_unmanaged_defaults(job: &ProjectAnalysisJob) {
        assert!(!job.apply_uefi_types && !job.propagate_uefi_tables && !job.discover_uefi_guids);
        assert!(!job.link_guid_candidates && !job.link_service_evidence);
    }

    #[test]
    fn only_a_managed_firmware_source_enables_the_supported_pipeline() {
        let mut existing = firmware();
        existing["firmware_existing_folder"] = json!("/existing");
        for fields in [firmware(), existing] {
            let job = plan(fields, None, &[]);
            job.validate().unwrap();
            assert_managed_defaults(&job);
        }
        verify_non_firmware_defaults();
    }

    fn verify_non_firmware_defaults() {
        for fields in [
            json!({}),
            json!({"folder":"/firmware"}),
            json!({"program_paths":["/PEI.efi"]}),
            json!({"firmware_workspace_path":"x.fv"}),
        ] {
            let job = plan(fields, None, &[]);
            assert_unmanaged_defaults(&job);
        }
    }

    #[test]
    fn explicit_choices_and_missing_capabilities_control_dependent_stages() {
        let mut fields = firmware();
        fields["apply_uefi_types"] = json!(false);
        fields["link_guid_candidates"] = json!(false);
        let job = plan(fields.clone(), None, &[]);
        assert!(!job.apply_uefi_types && !job.propagate_uefi_tables && !job.discover_uefi_guids);
        assert!(!job.link_guid_candidates && !job.link_service_evidence);
        fields["link_service_evidence"] = json!(true);
        assert!(plan(fields, None, &[]).validate().is_err());
        let limited = plan(
            firmware(),
            None,
            &["propagate_uefi_tables", "link_service_evidence"],
        );
        assert!(limited.discover_uefi_guids && limited.link_guid_candidates);
        assert!(!limited.propagate_uefi_tables && !limited.link_service_evidence);
        let retry = plan(firmware(), Some(&limited), &[]);
        assert!(!retry.propagate_uefi_tables && !retry.link_service_evidence);
    }
}
