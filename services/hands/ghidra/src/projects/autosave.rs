use super::*;
use briareus_scheduler::{Job, Outcome, now};

pub(crate) fn job_call(request: &crate::dispatch::NativeRequest) -> NativeCall<'_> {
    NativeCall {
        method: request.method.clone(),
        path: &request.path,
        query: &request.query,
        body: request.body.as_ref(),
        timeout: request.timeout,
    }
}

const EDIT_PREFIXES: &[&str] = &[
    "/set_",
    "/add_",
    "/apply_",
    "/clear_",
    "/clone_",
    "/create_",
    "/delete_",
    "/embed_",
    "/import_",
    "/link_",
    "/modify_",
    "/move_",
    "/propagate_",
    "/recover_",
    "/recreate_",
    "/remove_",
    "/rename_",
    "/resize_",
    "/resolve_",
];

fn changes_project(path: &str) -> bool {
    matches!(
        path,
        crate::bulk::BATCH
            | "/batch_rename_function_components"
            | "/batch_set_comments"
            | "/configure_analyzer"
            | "/discover_firmware_guids"
            | "/bind_firmware_existing_section"
            | "/run_analysis"
            | "/reanalyze"
            | "/disassemble_bytes"
            | "/merge_program_documentation"
            | "/run_ghidra_script"
            | "/run_script_inline"
            | "/checkin_program"
            | "/batch_firmware_relations"
            | "/run_firmware_relations"
    ) || EDIT_PREFIXES.iter().any(|prefix| path.starts_with(prefix))
}

pub(super) fn mutation(call: &ProjectCall<'_>) -> bool {
    changes_project(call.path)
        && !["dry_run", "verify_only"].iter().any(|&key| {
            call.query.get(key).is_some_and(|v| v == "true")
                || call
                    .body
                    .is_some_and(|body| body.get(key) == Some(&Value::Bool(true)))
        })
}

impl ProjectLease<'_> {
    pub(super) async fn prepare_call(
        &mut self,
        call: &ProjectCall<'_>,
        delay: Option<u64>,
    ) -> Result<Option<Value>, EngineError> {
        let path = call.path;
        if matches!(
            path,
            "/close_program" | "/restore_project" | "/archive_project"
        ) || (delay.is_none() && mutation(call))
        {
            self.flush_changes().await?;
        }
        if !matches!(path, "/save_all_programs" | "/save_program") {
            return Ok(None);
        }
        let Some(seconds) = delay else {
            return Ok(None);
        };
        if path == "/save_program" {
            self.validate_save_target(call.query.get("program")).await?;
        }
        self.enqueue_save(seconds).await.map(Some)
    }

    async fn validate_save_target(
        &mut self,
        selector: Option<&String>,
    ) -> Result<bool, EngineError> {
        let invalid = EngineError::Invalid("select exactly one open program");
        let Some(selector) = selector.filter(|s| !s.trim().is_empty()) else {
            return Err(invalid);
        };
        let query = BTreeMap::new();
        let call = NativeCall::get("/list_open_programs", &query, MANAGEMENT_TIMEOUT);
        let result = self.dispatch_call(call).await?;
        match_target(&result, selector)
    }

    async fn enqueue_save(&self, seconds: u64) -> Result<Value, EngineError> {
        let id = self.project.id()?;
        let merged = self.pool.saves.generation(&id).is_some();
        let job = self.pool.persist_save(&id).await?;
        let seconds = job.idle_timeout(Duration::from_secs(seconds)).as_secs();
        Ok(json!({"autosave_enabled":true,"queued":true,"saved":false,
            "coalesced":merged,"project_id":id,"delay_seconds":seconds,
            "session_generation":self.pool.activity.generation(&id),
            "scope":"open_programs","status":"queued",
            "message":format!("Autosave is enabled. Save queued for this project after {seconds} seconds without changes. Do not call save again. Changes are saved automatically.")}))
    }
}

fn match_target(result: &Value, selector: &str) -> Result<bool, EngineError> {
    let programs = result["programs"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    let count = programs
        .iter()
        .filter(|p| p["name"].as_str() == Some(selector) || p["path"].as_str() == Some(selector))
        .count();
    if count != 1 {
        return Err(EngineError::Invalid("select exactly one open program"));
    }
    Ok(programs.len() == 1)
}

impl ProjectLease<'_> {
    pub(super) async fn flush_changes(&mut self) -> Result<(), EngineError> {
        let id = self.project.id()?;
        self.pool
            .flush_pending(self.index, &mut self.state, &id)
            .await
    }

    pub(super) async fn record_change(
        &self,
        result: &mut Result<Value, EngineError>,
        managed: bool,
        delay: Option<u64>,
    ) {
        let Ok(value) = result else { return };
        if !confirmed_change(value) {
            return;
        }
        let Ok(id) = self.project.id() else { return };
        if managed {
            if delay.is_some() {
                self.pool.saves.touch(&id);
            }
            return;
        }
        let queued = delay.is_some() && self.pool.persist_save(&id).await.is_ok();
        if value.is_object() {
            value["autosave"] = json!({"enabled":delay.is_some(),"delay_seconds":delay,"queued":queued,
                "session_generation":self.pool.activity.generation(&id)});
        }
    }
}

pub(super) fn pending_batch_change(value: &Value) -> bool {
    !confirmed_batch_save(value)
        && value["items"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                (row["applied"] == true && row["replayed"] != true) || row["committed"] == true
            })
        })
}

pub(super) fn confirmed_batch_save(value: &Value) -> bool {
    value["saved"] == true
        && value["completed"] == true
        && value["save_attempted"] == true
        && value["save_error"].is_null()
        && value["success"] != false
        && !receipt_errors(value)
}

fn confirmed_change(value: &Value) -> bool {
    value["success"] != false
        && value["changed"] != false
        && value["error"].is_null()
        && value["dry_run"] != true
        && value["verify_only"] != true
}

impl ProjectPool {
    // Include terminal failures in the existing node-wide overview invalidation.
    // Never hold project locks or wait for storage on a clean pool.
    pub(super) async fn add_save_statuses(&self, result: &mut Value) {
        let Some(queue) = self.schedule.get() else {
            return;
        };
        let Some(workers) = result["workers"].as_array_mut() else {
            return;
        };
        let keys = self.pending_save_keys(workers);
        let fetch = queue.scoped_jobs("autosave", &keys);
        let Ok(Ok(jobs)) = tokio::time::timeout(Duration::from_millis(500), fetch).await else {
            return;
        };
        for row in workers {
            if let Some(job) = row["project_id"].as_str().and_then(|id| jobs.get(id)) {
                row["autosave_status"] = json!(current_save_status(&self.saves, job));
            }
        }
    }

    fn pending_save_keys(&self, workers: &[Value]) -> Vec<String> {
        workers
            .iter()
            .filter_map(|row| row["project_id"].as_str())
            .filter(|id| self.saves.generation(id).is_some())
            .map(str::to_owned)
            .collect()
    }

    async fn persist_save(&self, id: &str) -> Result<Job, EngineError> {
        let queue = self.schedule.get().ok_or(EngineError::Configuration)?;
        self.saves.persist(queue,"autosave",id).await.map_err(|_|EngineError::Rejected(
            "Autosave was not confirmed by PostgreSQL. Check project status before retrying.".into()))
    }

    pub(super) async fn save_status(&self, id: &str) -> &'static str {
        let Some(queue) = self.schedule.get() else {
            return "idle";
        };
        if self.saves.generation(id).is_none() {
            return "idle";
        }
        match queue.scoped_job("autosave", id).await {
            Ok(Some(job)) => current_save_status(&self.saves, &job),
            _ => "pending",
        }
    }

    pub(super) fn autosave_delay(&self) -> Option<u64> {
        self.schedule.get()?;
        let policy = self.settings.get()?.policy().ok()?;
        policy
            .autosave_enabled
            .then_some(policy.autosave_delay_seconds)
    }

    pub(super) async fn check_project_limit(&self) -> Result<(), EngineError> {
        let Some(settings) = self.settings.get() else {
            return Ok(());
        };
        let limit = settings.policy()?.max_open_projects;
        if limit != 0 && self.routes.lock().await.assignments.len() >= limit {
            return Err(EngineError::CallerRejected(
                "Open project limit reached. Close an unused project first.".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn clear_pending(&self, index: usize, id: &str) {
        if self.saves.generation(id).is_some() {
            self.saves.forget(id);
            self.workers[index]
                .save_revision
                .fetch_add(1, Ordering::Release);
        }
    }

    pub(super) fn forget_project(&self, id: &str) {
        self.activity.forget(id);
        self.coverage.forget(id);
        if self.saves.generation(id).is_some() {
            self.saves.forget(id);
        }
    }

    pub(super) async fn flush_pending(
        &self,
        index: usize,
        state: &mut Slot,
        id: &str,
    ) -> Result<(), EngineError> {
        if self.saves.generation(id).is_some() {
            if !confirmed_lease_close(state, id) {
                return Err(EngineError::OutcomeUnknown);
            }
            Self::save_verified_project(&self.workers[index], state).await?;
            self.coverage.saved(id);
            self.clear_pending(index, id);
        }
        Ok(())
    }

    fn save_guard(&self, job: &Job, state: &Slot, delay: Duration) -> Option<Outcome> {
        let Some(last) = self.saves.last_activity(job) else {
            return Some(Outcome::Cancelled);
        };
        if !confirmed_lease_close(state, &job.resource_id) {
            return Some(Outcome::Blocked("native_outcome_unknown"));
        }
        let due = last.saturating_add(job.idle_timeout(delay).as_millis() as i64);
        (!job.manual && due > now()).then_some(Outcome::Deferred(due))
    }

    pub(crate) async fn autosave(&self, job: &Job, delay: Duration) -> Outcome {
        let Ok(index) = self.assigned_worker(&job.resource_id).await else {
            return Outcome::Cancelled;
        };
        let worker = &self.workers[index];
        let Ok(mut state) = worker.state.try_lock() else {
            return Outcome::Deferred(now() + 1000);
        };
        if let Some(result) = self.save_guard(job, &state, delay) {
            return result;
        }
        if !worker.enabled.load(Ordering::Acquire) || worker.queued.load(Ordering::Acquire) > 0 {
            return Outcome::Deferred(now() + 1000);
        }
        let _operation = ProjectOperation::new(worker);
        self.run_save(index, &mut state, &job.resource_id).await
    }

    async fn run_save(&self, index: usize, state: &mut Slot, id: &str) -> Outcome {
        let result = self.flush_pending(index, state, id).await;
        match result {
            Ok(()) => Outcome::Done,
            Err(_) if *state == Slot::Uncertain => Outcome::Blocked("native_outcome_unknown"),
            Err(_) => Outcome::Retry("native_save"),
        }
    }
}

impl ProjectLease<'_> {
    pub(super) async fn before_job(
        &mut self,
        call: &NativeCall<'_>,
        delay: Option<u64>,
    ) -> Result<(), EngineError> {
        if call.path == "/close_program" || (mutation(call) && delay.is_none()) {
            self.flush_changes().await?;
        }
        Ok(())
    }
    pub(super) async fn reconcile_save(
        &mut self,
        path: &str,
        selector: Option<&String>,
        result: &Value,
    ) -> Result<(), EngineError> {
        let batch = path == crate::bulk::BATCH && confirmed_batch_save(result);
        if !batch && !explicit_save(path, result) {
            return Ok(());
        }
        let id = self.project.id()?;
        if self.pool.saves.generation(&id).is_none() {
            return Ok(());
        }
        let matches = matches_saved_program(batch, selector, result);
        if path == "/save_all_programs" || (matches && self.validate_save_target(selector).await?) {
            self.pool.clear_pending(self.index, &id);
        }
        Ok(())
    }
}

fn matches_saved_program(batch: bool, selector: Option<&String>, result: &Value) -> bool {
    batch || selector.is_some_and(|s| Some(s.as_str()) == result["program"].as_str())
}

fn explicit_save(path: &str, result: &Value) -> bool {
    matches!(path, "/save_program" | "/save_all_programs") && saved(result)
}

pub(crate) fn saved(result: &Value) -> bool {
    result["success"] == true && !receipt_errors(result)
}

pub(crate) fn receipt_errors(result: &Value) -> bool {
    !result["error"].is_null()
        || (!result["errors"].is_null() && !result["errors"].as_array().is_some_and(Vec::is_empty))
}

fn current_save_status(saves: &briareus_scheduler::Activity, job: &Job) -> &'static str {
    let Some(last) = saves.last_activity(job) else {
        return "pending";
    };
    match job.status.as_str() {
        // A manual cancellation also covers changes still in the activity batch.
        "cancelled" if last <= job.last_activity.max(job.updated_at) => "cancelled",
        "failed" if last <= job.last_activity => "failed",
        _ => "pending",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_status_only_applies_to_the_current_save() {
        let saves = briareus_scheduler::Activity::default();
        let plan = briareus_scheduler::Plan::Idle { seconds: 5 };
        let mut job = Job::new("autosave", "demo", plan).unwrap();
        saves.touch_at("demo", 100);
        job.generation = saves.generation("demo").unwrap();
        job.last_activity = 100;
        job.status = "failed".into();
        assert_eq!(current_save_status(&saves, &job), "failed");
        saves.touch_at("demo", 101);
        assert_eq!(current_save_status(&saves, &job), "pending");
        job.status = "cancelled".into();
        job.updated_at = 101;
        assert_eq!(current_save_status(&saves, &job), "cancelled");
        saves.touch_at("demo", 102);
        assert_eq!(current_save_status(&saves, &job), "pending");
        saves.refresh_deadlines(true);
        job.last_activity = 102;
        assert_eq!(current_save_status(&saves, &job), "pending");
    }

    #[test]
    fn verification_is_read_only() {
        let query = BTreeMap::new();
        let body = Arguments::from_iter([("verify_only".into(), json!(true))]);
        let mut call = NativeCall::get("/apply_firmware_uefi_types", &query, MANAGEMENT_TIMEOUT);
        call.method = Method::POST;
        call.body = Some(&body);
        assert!(!mutation(&call));
        call.path = "/propagate_firmware_table_types";
        assert!(!mutation(&call));
        call.body = None;
        assert!(mutation(&call));
        call.path = "/discover_firmware_guids";
        assert!(mutation(&call));
        assert!(!confirmed_change(&json!({"success":true,"changed":false})));
    }

    #[test]
    fn single_save_covers_only_the_sole_open_program() {
        let single = json!({"programs":[{"name":"a","path":"/folder/a"}]});
        assert!(match_target(&single, "a").unwrap());
        assert!(match_target(&single, "/folder/a").unwrap());
        let several = json!({"programs":[{"name":"a"},{"name":"b"}]});
        assert!(!match_target(&several, "a").unwrap());
    }

    #[test]
    fn dry_runs_and_inspection_do_not_schedule_saves() {
        let query = BTreeMap::new();
        let mut call = NativeCall::get("/get_project_info", &query, MANAGEMENT_TIMEOUT);
        assert!(!mutation(&call));
        call.path = "/configure_analyzer";
        assert!(mutation(&call));
        call.method = Method::POST;
        call.path = "/recover_call_site";
        let body = Arguments::from_iter([("dry_run".into(), json!(true))]);
        call.body = Some(&body);
        assert!(!mutation(&call));
        let params = BTreeMap::from([("dry_run".into(), "true".into())]);
        call.body = None;
        call.query = &params;
        assert!(!mutation(&call));
    }
}

#[test]
fn partial_batch_schedules_recovery_and_verified_final_save_reconciles() {
    let mut reply = json!({"items":[{"applied":true,"replayed":false}]});
    assert!(pending_batch_change(&reply));
    reply["items"][0]["replayed"] = json!(true);
    assert!(!pending_batch_change(&reply));
    reply["items"][0]["replayed"] = json!(false);
    reply["saved"] = json!(true);
    reply["save_attempted"] = json!(true);
    assert!(pending_batch_change(&reply));
    reply["completed"] = json!(true);
    assert!(confirmed_batch_save(&reply));
    assert!(!pending_batch_change(&reply));
    reply["save_attempted"] = json!(false);
    assert!(!confirmed_batch_save(&reply));
}
