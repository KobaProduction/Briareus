//! Opt-in acceptance of an existing, restored and disposable firmware corpus.
//! Native Ghidra owns artifacts and all analysis work; this client checks the
//! public Analyzer-G contract without changing an analyst's source project.
use super::*;
use rmcp::model::Tool;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

type ExportIdentity = (Value, Value);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CorpusAcceptance {
    ExistingBindings,
    CompleteNativeAnalysis,
}

impl CorpusAcceptance {
    fn requires_full_analysis(self) -> bool {
        self == Self::CompleteNativeAnalysis
    }
}
const FULL_STAGES: &[&str] = &[
    "repair_compact_pe_mappings",
    "recover_functions",
    "apply_uefi_types",
    "discover_uefi_guids",
    "propagate_uefi_tables",
    "link_guid_candidates",
    "link_service_evidence",
    "export_c",
];

struct CorpusFixture {
    project: String,
    folder: String,
    source: String,
    digest: String,
    program_count: usize,
    missing_mappings: usize,
    expected_repairs: usize,
    deadline: Duration,
    mode: CorpusAcceptance,
}

fn bounded_corpus_source(source: &str) -> String {
    assert!(
        Path::new(source)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    );
    let root = PathBuf::from(std::env::var("ANALYZER_G_TEST_WORKSPACE").unwrap());
    let bytes = std::fs::read(root.join(source)).unwrap();
    assert!(!bytes.is_empty() && bytes.len() <= 256 * 1024 * 1024);
    let digest = sha256_hex(bytes);
    assert_eq!(
        digest,
        std::env::var("ANALYZER_G_TEST_FIRMWARE_SHA256").unwrap()
    );
    digest
}

fn count_mapping_skips(rows: &[Value]) -> usize {
    rows.iter()
        .filter(|row| {
            row["event"] == "program_skipped"
                && row["reason"] == "no_initialized_executable_mapping"
        })
        .count()
}

fn fixture_expected_repairs(mode: CorpusAcceptance) -> usize {
    if !mode.requires_full_analysis() {
        return 0;
    }
    std::env::var("ANALYZER_G_TEST_EXPECTED_REPAIRS")
        .unwrap()
        .parse()
        .unwrap()
}

fn fixture_counts(mode: CorpusAcceptance) -> (usize, usize, usize) {
    let count: usize = std::env::var("ANALYZER_G_TEST_EXISTING_COUNT")
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=512).contains(&count));
    let missing: usize = std::env::var("ANALYZER_G_TEST_EXISTING_MISSING_MAPPING")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    assert!(missing <= count);
    (count, missing, fixture_expected_repairs(mode))
}

fn job_budget(mode: CorpusAcceptance, missing: usize, repairs: usize, count: usize) -> Duration {
    if !mode.requires_full_analysis() {
        return Duration::from_secs(900);
    }
    let seconds: u64 = std::env::var("ANALYZER_G_TEST_JOB_BUDGET_SECONDS")
        .unwrap()
        .parse()
        .unwrap();
    assert!((900..=14400).contains(&seconds));
    assert_eq!(
        missing, 0,
        "Full acceptance cannot waive missing executable mappings"
    );
    assert!(repairs <= count);
    Duration::from_secs(seconds)
}

impl CorpusFixture {
    fn from_env(mode: CorpusAcceptance) -> Self {
        let project = std::env::var("ANALYZER_G_TEST_PROJECT").unwrap();
        assert!(project.starts_with("analyzer_g_acceptance_"));
        let source = std::env::var("ANALYZER_G_TEST_FIRMWARE").unwrap();
        let digest = bounded_corpus_source(&source);
        let (program_count, missing_mappings, expected_repairs) = fixture_counts(mode);
        let deadline = job_budget(mode, missing_mappings, expected_repairs, program_count);
        Self {
            project,
            folder: std::env::var("ANALYZER_G_TEST_EXISTING_FOLDER").unwrap(),
            source,
            digest,
            program_count,
            missing_mappings,
            expected_repairs,
            deadline,
            mode,
        }
    }

    fn job_request(&self, job_id: &str, project_id: &str, previous: Option<&str>) -> Value {
        let mut args = self.job_request_metadata(job_id, project_id);
        if self.mode.requires_full_analysis() {
            for stage in FULL_STAGES {
                if *stage == "export_c" {
                    args["output"][*stage] = json!(true);
                } else {
                    args["stages"][*stage] = json!(true);
                }
            }
            if let Some(prior) = previous {
                args["resume"]["resume_from"] = json!(prior);
            }
        }
        args
    }

    fn job_request_metadata(&self, job_id: &str, project_id: &str) -> Value {
        json!({
            "job_id":job_id, "project_id":project_id, "timeout_seconds":240,
            "scope":{
                "firmware_workspace_path":self.source, "firmware_sha256":self.digest,
                "firmware_existing_folder":self.folder, "max_programs":self.program_count
            }
        })
    }
}

fn log_corpus_progress(status: &Value, previous: &mut (u64, u64, String)) {
    let progress = &status["project_progress"];
    let stage = progress["stage"].as_str().unwrap_or("").to_owned();
    let bound = progress["firmware_bound_existing"].as_u64().unwrap_or(0);
    let verified = progress["verified"].as_u64().unwrap_or(0);
    let current = (bound / 25, verified / 25, stage.clone());
    if current != *previous || status["terminal"] == true {
        println!(
            "Existing corpus progress: {stage}; bound={bound}; verified={verified}; failed={}",
            progress["failed"]
        );
        *previous = current;
    }
}
impl FirmwareMcpClient {
    async fn verify_catalog(&self, mode: CorpusAcceptance) {
        let tools = self.session.peer().list_all_tools().await.unwrap();
        let job_tool = tools
            .iter()
            .find(|tool| tool.name == "start_project_analysis_job")
            .unwrap();
        assert_eq!(
            job_tool.input_schema["properties"]["scope"]["properties"]["firmware_existing_folder"]
                ["type"],
            "string"
        );
        assert!(!tools.iter().any(|tool| matches!(
            tool.name.as_ref(),
            "match_firmware_existing" | "bind_firmware_existing_section"
        )));
        if mode.requires_full_analysis() {
            verify_full_catalog(job_tool, &tools);
        }
    }

    async fn open_existing_project(&self, fixture: &CorpusFixture) -> String {
        let projects = self
            .call(
                "project_read",
                json!({"operation":"list_projects","query":fixture.project}),
            )
            .await;
        let id = Self::exact_project_id(&projects, fixture);
        self.call(
            "project_session",
            json!({"operation":"open_project","project_id":id}),
        )
        .await;
        self.assert_project_count(&id, fixture.program_count).await;
        id
    }

    fn exact_project_id(projects: &Value, fixture: &CorpusFixture) -> String {
        let found: Vec<_> = projects["projects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|value| value["name"] == fixture.project)
            .collect();
        assert_eq!(found.len(), 1);
        found[0]["project_id"].as_str().unwrap().to_owned()
    }

    async fn assert_project_count(&self, id: &str, count: usize) {
        let info = self
            .call(
                "project_read",
                json!({"operation":"get_project_info","project_id":id}),
            )
            .await;
        assert_eq!(info["program_count"], count);
    }

    async fn await_job(&self, id: &str, deadline: Duration) -> Value {
        tokio::time::timeout(deadline, self.poll_job(id))
            .await
            .expect("Existing corpus job exceeded test budget")
    }

    async fn poll_job(&self, id: &str) -> Value {
        let mut last = (0, 0, String::new());
        loop {
            let status = self
                .call("job_query", json!({"operation":"job_status","job_id":id}))
                .await;
            log_corpus_progress(&status, &mut last);
            if status["terminal"] == true {
                return status;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn read_job(&self, id: &str, expected: u64) -> (Vec<Value>, String, u64) {
        let mut cursor = 0;
        let mut output = String::new();
        loop {
            let part = self.read_job_page(id, cursor).await;
            output.push_str(part["output"].as_str().unwrap());
            let next = part["next_cursor"].as_u64().unwrap();
            assert!(next <= expected && (next > cursor || part["eof"] == true));
            cursor = next;
            if part["eof"] == true {
                break;
            }
        }
        let rows = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (rows, output, cursor)
    }

    async fn read_job_page(&self, id: &str, cursor: u64) -> Value {
        self.call(
            "job_query",
            json!({
                "operation":"job_read","job_id":id, "cursor":cursor, "max_bytes":65536
            }),
        )
        .await
    }

    async fn job_proof(&self, project_id: &str, job_id: &str) -> Value {
        self.call(
            "job_query",
            json!({
                "operation":"verify_project_analysis_job","project_id":project_id, "job_id":job_id
            }),
        )
        .await
    }

    async fn release(&self, id: &str) {
        self.call(
            "project_session",
            json!({"operation":"release_project_session","project_id":id}),
        )
        .await;
    }
}

fn verify_full_catalog(job: &Tool, tools: &[Tool]) {
    for name in FULL_STAGES {
        let section = if *name == "export_c" {
            "output"
        } else {
            "stages"
        };
        assert_eq!(
            job.input_schema["properties"][section]["properties"][*name]["type"], "boolean",
            "Missing full-job capability: {name}"
        );
    }
    assert!(
        tools
            .iter()
            .any(|tool| tool.name == "verify_project_analysis_job")
    );
}

#[derive(Default)]
struct CorpusState {
    previous_job: Option<String>,
    exports: BTreeMap<String, ExportIdentity>,
}

struct CorpusAttempt<'a> {
    client: &'a FirmwareMcpClient,
    fixture: &'a CorpusFixture,
    project_id: &'a str,
    state: &'a mut CorpusState,
}

impl CorpusAttempt<'_> {
    async fn run(&mut self, repeat: usize) {
        let id = Uuid::new_v4().to_string();
        let request =
            self.fixture
                .job_request(&id, self.project_id, self.state.previous_job.as_deref());
        self.client
            .call("start_project_analysis_job", request.clone())
            .await;
        println!("Existing corpus job: {id}");
        self.verify_completed_job(&id, request, repeat).await;
        self.state.previous_job = Some(id);
        self.release_for_resume(repeat).await;
    }

    async fn verify_completed_job(&mut self, id: &str, request: Value, repeat: usize) {
        let result = self.client.await_job(id, self.fixture.deadline).await;
        println!("Existing corpus terminal status: {result}");
        let expected = result["retained_bytes"].as_u64().unwrap();
        let (rows, output, cursor) = self.client.read_job(id, expected).await;
        self.verify_attempt(&result, &rows, &output, cursor).await;
        if self.fixture.mode.requires_full_analysis() {
            self.verify_full_attempt(id, &result, &rows, repeat).await;
        }
        self.assert_idempotent_submission(id, request, &result)
            .await;
    }

    async fn verify_attempt(&self, result: &Value, rows: &[Value], output: &str, cursor: u64) {
        self.verify_binding(result, rows);
        verify_persisted_output(result, output, cursor);
        self.client
            .assert_project_count(self.project_id, self.fixture.program_count)
            .await;
        self.verify_missing_mappings(result, rows);
        self.verify_terminal_progress(result);
    }

    fn verify_binding(&self, result: &Value, rows: &[Value]) {
        let bound: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "firmware_section_verified")
            .collect();
        assert_eq!(
            result["project_progress"]["firmware_bound_existing"],
            self.fixture.program_count
        );
        assert_eq!(bound.len(), self.fixture.program_count);
        assert!(
            bound
                .iter()
                .all(|row| row["existing_binding"] == true && row["reused"] == true)
        );
        self.verify_binding_identities(&bound);
    }

    fn verify_binding_identities(&self, bound: &[&Value]) {
        let identities: BTreeSet<_> = bound
            .iter()
            .map(|row| row["domain_file_id"].as_str().unwrap())
            .collect();
        assert_eq!(identities.len(), self.fixture.program_count);
    }

    fn verify_missing_mappings(&self, result: &Value, rows: &[Value]) {
        log_mapping_diagnostics(rows);
        let missing = count_mapping_skips(rows);
        let unmapped = rows
            .iter()
            .filter(|row| row["event"] == "firmware_section_verified")
            .filter(|row| row["native_mapping_verified"] == false)
            .count();
        assert_eq!(missing, self.fixture.missing_mappings);
        assert_eq!(unmapped, self.fixture.missing_mappings);
        assert_eq!(
            result["project_progress"]["firmware_mapping_unavailable"],
            self.fixture.missing_mappings
        );
    }

    fn verify_terminal_progress(&self, result: &Value) {
        let progress = &result["project_progress"];
        assert_eq!(progress["failed"], 0);
        assert_eq!(progress["skipped"], self.fixture.missing_mappings);
        assert_eq!(
            progress["verified"],
            self.fixture.program_count - self.fixture.missing_mappings
        );
        let status = if self.fixture.missing_mappings == 0 {
            "succeeded"
        } else {
            "failed"
        };
        assert_eq!(result["state"], status, "{result}");
    }

    async fn verify_full_attempt(
        &mut self,
        job_id: &str,
        result: &Value,
        rows: &[Value],
        repeat: usize,
    ) {
        let progress = &result["project_progress"];
        self.verify_full_progress(progress, repeat);
        let proof = self.client.job_proof(self.project_id, job_id).await;
        self.verify_coverage(&proof, progress);
        self.verify_exports(rows, repeat);
        if repeat > 0 {
            self.verify_reuse(progress);
        }
        println!("Verified requested native stages and C export: {proof}");
    }

    fn verify_full_progress(&self, progress: &Value, repeat: usize) {
        let repairs = if repeat == 0 {
            self.fixture.expected_repairs
        } else {
            0
        };
        assert_eq!(progress["firmware_mapping_repaired"], repairs);
        assert_eq!(progress["export_complete"], self.fixture.program_count);
        assert_eq!(progress["export_incomplete"], 0);
        Self::verify_no_incomplete_stages(progress);
        self.verify_full_bool_progress(progress);
    }

    fn verify_no_incomplete_stages(progress: &Value) {
        for name in [
            "recovery_incomplete",
            "uefi_typing_incomplete",
            "uefi_table_incomplete",
            "guid_discovery_incomplete",
            "functions_failed",
            "functions_unknown",
            "functions_not_attempted",
        ] {
            assert_eq!(progress[name], 0, "Incomplete {name}: {progress}");
        }
    }

    fn verify_full_bool_progress(&self, progress: &Value) {
        for name in [
            "guid_candidate_incomplete",
            "dispatch_incomplete",
            "service_evidence_incomplete",
        ] {
            assert_eq!(progress[name], false, "Incomplete {name}: {progress}");
        }
    }

    fn verify_coverage(&self, proof: &Value, progress: &Value) {
        assert_eq!(proof["complete_requested_scope"], true, "{proof}");
        assert_eq!(proof["firmware_source_scope_verified"], true);
        assert_eq!(proof["complete_c_coverage"], true);
        assert_eq!(proof["planned_programs"], self.fixture.program_count);
        assert_eq!(proof["artifacts_verified"], self.fixture.program_count);
        assert_eq!(proof["functions_verified"], progress["functions_succeeded"]);
        assert_eq!(
            proof["external_without_local_body"],
            progress["external_without_local_body"]
        );
        assert_eq!(proof["corpus_complete"], false);
    }

    fn verify_exports(&mut self, rows: &[Value], repeat: usize) {
        let artifacts: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "program_verified")
            .collect();
        assert_eq!(artifacts.len(), self.fixture.program_count);
        for row in artifacts {
            self.verify_artifact(row, repeat);
        }
    }

    fn verify_artifact(&mut self, row: &Value, repeat: usize) {
        let path = row["path"].as_str().unwrap().to_owned();
        let export = &row["export"];
        assert_eq!(export["artifact"]["readback_verified"], true);
        let identity = export["identity"].clone();
        let artifact = export["artifact"].clone();
        if repeat == 0 {
            assert!(
                self.state
                    .exports
                    .insert(path, (identity, artifact))
                    .is_none()
            );
        } else {
            assert_eq!(export["reused"], true);
            assert_eq!(self.state.exports.get(&path), Some(&(identity, artifact)));
        }
    }

    fn verify_reuse(&self, progress: &Value) {
        assert_eq!(progress["reused"], self.fixture.program_count);
        assert_eq!(
            progress["functions_reused"],
            progress["functions_succeeded"]
        );
    }

    async fn assert_idempotent_submission(&self, job: &str, request: Value, result: &Value) {
        self.client
            .call("start_project_analysis_job", request)
            .await;
        let receipt = self
            .client
            .call("job_query", json!({"operation":"job_status","job_id":job}))
            .await;
        assert_eq!(receipt["output_sha256"], result["output_sha256"]);
    }

    async fn release_for_resume(&self, repeat: usize) {
        if self.fixture.mode.requires_full_analysis() && repeat == 0 {
            self.client.release(self.project_id).await;
            self.client
                .call(
                    "project_session",
                    json!({"operation":"open_project","project_id":self.project_id}),
                )
                .await;
        }
    }
}

fn log_mapping_diagnostics(rows: &[Value]) {
    for row in rows.iter().filter(|row| {
        row["event"] == "program_skipped" && row["reason"] == "no_initialized_executable_mapping"
    }) {
        println!("Explicit no-executable-mapping diagnostic: {row}");
    }
    for row in rows.iter().filter(|row| {
        matches!(
            row["event"].as_str(),
            Some("program_failed" | "firmware_section_failed")
        )
    }) {
        println!("Confirmed local failure: {row}");
    }
}

fn verify_persisted_output(result: &Value, output: &str, cursor: u64) {
    assert_eq!(result["native_termination_confirmed"], true, "{result}");
    assert_eq!(result["output_truncated"], false);
    assert_eq!(result["output_discarded"], false);
    assert_eq!(result["output_bytes"].as_u64(), Some(cursor));
    assert_eq!(result["output_sha256"], sha256_hex(output.as_bytes()));
}

pub(super) async fn accept_existing_corpus(mode: CorpusAcceptance) {
    let fixture = CorpusFixture::from_env(mode);
    let client = FirmwareMcpClient::connect().await;
    client.verify_catalog(mode).await;
    let project_id = client.open_existing_project(&fixture).await;
    let mut state = CorpusState::default();
    let attempts = if mode.requires_full_analysis() { 2 } else { 1 };
    for repeat in 0..attempts {
        CorpusAttempt {
            client: &client,
            fixture: &fixture,
            project_id: &project_id,
            state: &mut state,
        }
        .run(repeat)
        .await;
    }
    client.release(&project_id).await;
    client.close().await;
}
