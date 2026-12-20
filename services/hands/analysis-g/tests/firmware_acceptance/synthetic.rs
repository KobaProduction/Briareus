//! Opt-in synthetic UEFI corpus contract. Uses a fresh disposable project and
//! checks that two analysis passes retain exact native and signature identities.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum FixturePass {
    FirstAnalysis,
    ReusedAnalysis,
}

impl FixturePass {
    fn is_reuse(self) -> bool {
        self == Self::ReusedAnalysis
    }
}

struct SyntheticFirmware {
    client: FirmwareMcpClient,
    project_id: String,
    digest: String,
    native_ids: BTreeMap<String, String>,
    signatures: BTreeMap<String, String>,
}

fn synthetic_digest() -> String {
    let root = std::path::PathBuf::from(std::env::var("ANALYZER_G_TEST_WORKSPACE").unwrap());
    let bytes = std::fs::read(root.join("firmware.fv")).unwrap();
    assert!(!bytes.is_empty() && bytes.len() < 1024 * 1024);
    sha256_hex(bytes)
}

fn assert_synthetic_catalog(tools: &[rmcp::model::Tool]) {
    let job_tool = tools
        .iter()
        .find(|tool| tool.name == "start_project_analysis_job")
        .unwrap();
    for field in ["firmware_workspace_path", "firmware_sha256"] {
        assert_eq!(
            job_tool.input_schema["properties"]["scope"]["properties"][field]["type"],
            "string"
        );
    }
    assert_eq!(
        job_tool.input_schema["properties"]["stages"]["properties"]["apply_uefi_types"]["type"],
        "boolean"
    );
    assert!(!tools.iter().any(|tool| internal_firmware_tool(&tool.name)));
}

fn internal_firmware_tool(name: &str) -> bool {
    matches!(
        name,
        "import_firmware_section"
            | "apply_firmware_uefi_types"
            | "propagate_firmware_table_types"
            | "discover_firmware_guids"
    ) || name.starts_with("artifact_stage_")
}

impl SyntheticFirmware {
    async fn start() -> Self {
        let digest = synthetic_digest();
        let client = FirmwareMcpClient::connect().await;
        let tools = client.session.peer().list_all_tools().await.unwrap();
        assert_synthetic_catalog(&tools);
        let name = format!("test_analyzer_g_firmware_{}", Uuid::new_v4().simple());
        let project = client
            .call(
                "project_create",
                json!({"operation":"create_project","name":name}),
            )
            .await;
        Self {
            project_id: project["project_id"].as_str().unwrap().to_owned(),
            client,
            digest,
            native_ids: BTreeMap::new(),
            signatures: BTreeMap::new(),
        }
    }

    fn job_request(&self, job_id: &str) -> Value {
        json!({
            "job_id":job_id, "project_id":self.project_id, "timeout_seconds":120,
            "scope":{
                "firmware_workspace_path":"firmware.fv",
                "firmware_sha256":self.digest, "max_programs":2
            },
            "output":{"export_c":true}
        })
    }

    async fn await_completion(&self, job_id: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(240), async {
            loop {
                let status = self
                    .client
                    .call(
                        "job_query",
                        json!({"operation":"job_status","job_id":job_id}),
                    )
                    .await;
                if status["terminal"] == true {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .expect("fixture job did not finish")
    }

    async fn read_job(&self, job_id: &str) -> (Value, Vec<Value>) {
        let output = self
            .client
            .call(
                "job_query",
                json!({"operation":"job_read","job_id":job_id, "cursor":0, "max_bytes":65536}),
            )
            .await;
        let rows = output["output"]
            .as_str()
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (output, rows)
    }

    async fn run(&mut self, pass: FixturePass) {
        let job_id = Uuid::new_v4().to_string();
        let request = self.job_request(&job_id);
        self.client
            .call("start_project_analysis_job", request.clone())
            .await;
        let result = self.await_completion(&job_id).await;
        let (output, rows) = self.read_job(&job_id).await;
        println!("firmware job status: {result}; output: {output}");
        self.verify_progress(&result, pass);
        assert_eq!(output["eof"], true);
        assert!(
            rows.iter()
                .any(|row| row["event"] == "guid_candidate_summary"
                    && row["complete"] == true
                    && row["service_evidence_incomplete"] == false)
        );
        assert_eq!(result["project_spec"]["link_service_evidence"], true);
        self.verify_native_ids(&rows, pass);
        self.verify_programs(&rows, pass);
        self.assert_idempotent_job(&job_id, request).await;
    }

    fn verify_progress(&self, result: &Value, pass: FixturePass) {
        assert_eq!(result["state"], "succeeded", "{result}");
        let progress = &result["project_progress"];
        for field in [
            "firmware_imported",
            "verified",
            "uefi_typing_verified",
            "uefi_table_verified",
            "guid_discovery_verified",
        ] {
            assert_eq!(progress[field], 2, "{field}");
        }
        assert_eq!(progress["service_evidence_incomplete"], false);
        assert_eq!(progress["dispatch_incomplete"], false);
        assert_eq!(progress["export_incomplete"], 0);
        self.verify_reuse_progress(progress, pass);
    }

    fn verify_reuse_progress(&self, progress: &Value, pass: FixturePass) {
        let changed = if pass.is_reuse() { 0 } else { 2 };
        assert_eq!(progress["uefi_typing_changed"], changed);
        assert_eq!(progress["uefi_typing_incomplete"], 0);
        assert_eq!(
            progress["firmware_reused"],
            if pass.is_reuse() { 2 } else { 0 }
        );
    }

    fn verify_native_ids(&mut self, rows: &[Value], pass: FixturePass) {
        let modules: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "firmware_section_verified")
            .collect();
        assert_eq!(modules.len(), 2);
        for module in modules {
            assert_eq!(module["native_inventory_reused"], true);
            let path = module["path"].as_str().unwrap().to_owned();
            let id = module["domain_file_id"].as_str().unwrap().to_owned();
            if pass.is_reuse() {
                assert_eq!(self.native_ids.get(&path), Some(&id));
            } else {
                assert!(self.native_ids.insert(path, id).is_none());
            }
        }
    }

    fn verify_programs(&mut self, rows: &[Value], pass: FixturePass) {
        let analyzed: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "program_verified")
            .collect();
        assert_eq!(analyzed.len(), 2);
        let mut phases = BTreeSet::new();
        for row in analyzed {
            phases.insert(self.verify_program(row, pass));
        }
        assert_eq!(phases, BTreeSet::from(["PEI", "DXE"]));
        assert_eq!(rows.last().unwrap()["corpus_complete"], false);
    }

    fn verify_program(&mut self, row: &Value, pass: FixturePass) -> &'static str {
        let typing = &row["uefi_typing"];
        assert_eq!(typing["complete"], true);
        assert_eq!(
            typing["state"],
            if pass.is_reuse() {
                "already_typed"
            } else {
                "applied"
            }
        );
        assert_eq!(typing["entry_abi_verified"], true);
        assert_eq!(typing["service_call_abi_verified"], false);
        assert_eq!(row["native_analyzed_flag"], true);
        assert_eq!(row["analysis_executed"], !pass.is_reuse());
        let phase = self.verify_entry_abi(&typing["evidence"]);
        self.verify_signature(row, typing, pass);
        phase
    }

    fn verify_entry_abi(&self, evidence: &Value) -> &'static str {
        match evidence["phase"].as_str().unwrap() {
            "PEI" => {
                assert_eq!(evidence["pointer_size"], 4);
                assert_eq!(evidence["calling_convention"], "__cdecl");
                "PEI"
            }
            "DXE" => {
                assert_eq!(evidence["pointer_size"], 8);
                assert_eq!(evidence["calling_convention"], "__fastcall");
                "DXE"
            }
            phase => panic!("Unexpected fixture phase {phase}"),
        }
    }

    fn verify_signature(&mut self, row: &Value, typing: &Value, pass: FixturePass) {
        let path = row["path"].as_str().unwrap().to_owned();
        let signature = typing["signature_sha256"].as_str().unwrap().to_owned();
        if pass.is_reuse() {
            assert_eq!(self.signatures.get(&path), Some(&signature));
        } else {
            assert!(self.signatures.insert(path, signature).is_none());
        }
    }

    async fn assert_idempotent_job(&self, id: &str, request: Value) {
        self.client
            .call("start_project_analysis_job", request)
            .await;
        let status = self
            .client
            .call("job_query", json!({"operation":"job_status","job_id":id}))
            .await;
        assert_eq!(status["state"], "succeeded");
    }

    async fn close(self) {
        self.client
            .call(
                "project_session",
                json!({"operation":"release_project_session","project_id":self.project_id}),
            )
            .await;
        self.client.close().await;
    }
}

pub(super) async fn accept_synthetic_firmware() {
    let mut fixture = SyntheticFirmware::start().await;
    fixture.run(FixturePass::FirstAnalysis).await;
    fixture.run(FixturePass::ReusedAnalysis).await;
    fixture.close().await;
}
