//! Public Analyzer-G catalog, Ghidra session, semantic projection and job contracts.
use super::*;

fn public_tool(tools: &[Tool], name: &str) -> bool {
    tools.iter().any(|tool| tool.name == name)
}

fn assert_synchronous_scripts_are_private(tools: &[Tool]) {
    for name in [
        "run_analysis_script_inline",
        "run_analysis_script",
        "run_script_inline",
        "run_ghidra_script",
    ] {
        assert!(!public_tool(tools, name), "{name} must remain private");
    }
}

fn required_public_tools(tools: &[Tool]) {
    assert_synchronous_scripts_are_private(tools);
    for name in [
        "query_actions",
        "action_behavior",
        "action_read",
        "edit_annotations",
        "query_annotations",
        "program_save",
        "program_session",
        "query_action_links",
        "type_read",
    ] {
        assert!(public_tool(tools, name), "missing {name}");
    }
}

fn verify_script_catalog(tools: &[Tool]) {
    assert!(public_tool(tools, "script_source"));
}

fn inspect_public_catalog(tools: &[Tool]) {
    println!("Actual compact public catalog: {} tools", tools.len());
    assert!(
        tools.len() < 100,
        "Semantic families must materially reduce public tools/list"
    );
    if std::env::var_os("ANALYZER_G_TEST_CATALOG").is_some() {
        println!("CATALOG_JSON={}", serde_json::to_string(tools).unwrap());
    }
    required_public_tools(tools);
    verify_script_catalog(tools);
}

fn verify_native_catalog(tools: &[Tool]) {
    assert!(public_tool(tools, "list_functions"));
    assert!(
        !tools.iter().any(|tool| {
            tool.name == "list_actions" || tool.name.starts_with("artifact_stage_")
        })
    );
}

fn verify_native_action_equivalence(native: &Value, semantic: &Value) {
    let source = native["functions"].as_array().unwrap();
    let public = semantic["actions"].as_array().unwrap();
    assert_eq!(source.len(), public.len());
    for (original, projected) in source.iter().zip(public) {
        assert_eq!(original["address"], projected["address"]);
        assert_eq!(original["name"], projected["name"]);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnnotationIntent {
    Preview,
    Commit,
}

impl AnnotationIntent {
    fn is_preview(self) -> bool {
        self == Self::Preview
    }
}

impl JavaMcpClient {
    pub(super) async fn open_program(&self, project_id: &str, program: &str) {
        self.call(
            "program_session",
            json!({"operation":"open_project_program",
                "project_id":project_id,"path":format!("/{program}"),"auto_analyze":false
            }),
        )
        .await;
    }
}

impl JavaFixture {
    pub(super) async fn prepare() -> Self {
        let project_name = std::env::var("ANALYZER_G_TEST_PROJECT").expect("test project name");
        assert!(project_name.starts_with("analyzer_g_acceptance_"));
        let program_name = std::env::var("ANALYZER_G_TEST_PROGRAM").expect("test program");
        let client = JavaMcpClient::connect(JavaEndpoint::AnalyzerG).await;
        let tools = client.session.peer().list_all_tools().await.unwrap();
        inspect_public_catalog(&tools);
        let fixture = Self {
            client,
            tools,
            project_name,
            program_name,
            project_id: String::new(),
        };
        fixture.prepare_optional_project().await;
        fixture.verify_lifecycle().await;
        fixture.verify_session_settings().await;
        fixture.open_existing_project().await
    }

    async fn prepare_optional_project(&self) {
        if std::env::var("ANALYZER_G_TEST_CREATE_FIXTURE").as_deref() != Ok("1") {
            return;
        }
        let query = json!({"query":self.project_name});
        assert_eq!(
            self.client
                .call(
                    "project_read",
                    json!({"operation":"list_projects",
            "query":query["query"]})
                )
                .await["count"],
            0
        );
        let created = self
            .client
            .call(
                "project_create",
                json!({"operation":"create_project","name":self.project_name}),
            )
            .await;
        self.import_fixture_file(created["project_id"].as_str().unwrap())
            .await;
    }

    async fn import_fixture_file(&self, id: &str) {
        let imported = self
            .client
            .call(
                "project_transfer_import",
                json!({"operation":"import_workspace_file",
                    "project_id":id, "workspace_path":self.program_name, "auto_analyze":true
                }),
            )
            .await;
        assert_eq!(imported["result"]["success"], true);
        self.client
            .call(
                "project_session",
                json!({"operation":"release_project_session","project_id":id}),
            )
            .await;
    }

    async fn verify_lifecycle(&self) {
        if !public_tool(&self.tools, "project_create") {
            return;
        }
        let name = format!("{}_lifecycle", self.project_name);
        let (id, worker) = self.create_lifecycle_project(&name).await;
        self.client
            .expect_error(
                "project_create",
                json!({
                    "operation":"create_project","name":name
                }),
            )
            .await;
        self.verify_worker_lifecycle(&id, worker).await;
        self.verify_project_deletion(&id, &name).await;
    }

    async fn create_lifecycle_project(&self, name: &str) -> (String, u64) {
        let created = self
            .client
            .call(
                "project_create",
                json!({"operation":"create_project","name":name}),
            )
            .await;
        assert_eq!(created["session"], "active");
        let id = created["project_id"].as_str().unwrap().to_owned();
        let worker_index = created["worker_index"].as_u64().unwrap();
        (id, worker_index)
    }

    async fn verify_worker_lifecycle(&self, id: &str, index: u64) {
        self.disable_worker_and_clear_queue(id, index).await;
        self.enable_worker_and_release(id, index).await;
    }

    async fn disable_worker_and_clear_queue(&self, id: &str, index: u64) {
        assert_eq!(self.project_session(id).await["session"], "active");
        let disabled = self
            .client
            .call(
                "worker_control",
                json!({"operation":"set_worker_enabled","worker_index":index,"enabled":false}),
            )
            .await;
        assert_eq!(disabled["enabled"], false);
        assert_eq!(self.project_session(id).await["session"], "available");
        let cleared = self
            .client
            .call(
                "worker_control",
                json!({"operation":"clear_worker_queue","worker_index":index}),
            )
            .await;
        assert_eq!(cleared["cancelled_total"], 0);
    }

    async fn enable_worker_and_release(&self, id: &str, index: u64) {
        self.client
            .call(
                "worker_control",
                json!({"operation":"set_worker_enabled","worker_index":index,"enabled":true}),
            )
            .await;
        self.client
            .call(
                "project_session",
                json!({"operation":"open_project","project_id":id}),
            )
            .await;
        self.client
            .call(
                "project_session",
                json!({"operation":"release_project_session","project_id":id}),
            )
            .await;
        assert_eq!(self.project_session(id).await["session"], "available");
    }

    async fn verify_project_deletion(&self, id: &str, name: &str) {
        self.client
            .call(
                "project_session",
                json!({"operation":"open_project","project_id":id}),
            )
            .await;
        let removed = self
            .client
            .call(
                "project_delete",
                json!({"operation":"delete_project","project_id":id}),
            )
            .await;
        assert_eq!(removed["deleted"], true);
        assert_eq!(
            self.client
                .call(
                    "project_read",
                    json!({"operation":"list_projects","query":name})
                )
                .await["count"],
            0
        );
    }

    async fn verify_session_settings(&self) {
        if !public_tool(&self.tools, "project_read") {
            return;
        }
        let settings = self
            .client
            .call(
                "project_read",
                json!({"operation":"project_session_settings",}),
            )
            .await;
        assert!(settings["idle_timeout_seconds"].is_number());
        self.set_and_restore_idle_timeout(settings["idle_timeout_seconds"].clone())
            .await;
        println!("Persistent session settings MCP contract passed");
    }

    async fn set_and_restore_idle_timeout(&self, previous: Value) {
        let changed = self
            .client
            .call(
                "worker_control",
                json!({"operation":"set_project_idle_timeout","idle_timeout_seconds":60}),
            )
            .await;
        assert_eq!(changed["idle_timeout_seconds"], 60.0);
        let restored = self
            .client
            .call(
                "worker_control",
                json!({"operation":"set_project_idle_timeout","idle_timeout_seconds":previous}),
            )
            .await;
        assert_eq!(restored["idle_timeout_seconds"], previous);
    }

    async fn open_existing_project(mut self) -> Self {
        let projects = self
            .client
            .call(
                "project_read",
                json!({"operation":"list_projects","query":self.project_name}),
            )
            .await;
        assert_eq!(projects["count"], 1);
        let id = projects["projects"][0]["project_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let opened = self
            .client
            .call(
                "project_session",
                json!({"operation":"open_project","project_id":id}),
            )
            .await;
        assert_eq!(opened["session"], "active");
        self.client.open_program(&id, &self.program_name).await;
        self.project_id = id;
        self
    }

    pub(super) async fn project_session(&self, id: &str) -> Value {
        self.client
            .call(
                "project_read",
                json!({"operation":"project_session_info","project_id":id}),
            )
            .await
    }

    pub(super) async fn verify_program_selection(&self) {
        let id = &self.project_id;
        let active = self
            .client
            .call(
                "program_read",
                json!({
                    "operation":"list_active_programs","project_id":id
                }),
            )
            .await;
        println!("Open programs: {active}");
        for topic in ["health", "connection", "version", "project_state"] {
            let response = self
                .client
                .call(
                    "diagnostics",
                    json!({
                        "topic":topic,"project_id":id
                    }),
                )
                .await;
            assert!(!response.is_null(), "{topic}");
        }
        let schema = self
            .client
            .call("diagnostics", json!({"topic":"capabilities"}))
            .await;
        assert!(schema["groups"].is_array());
        self.verify_number_conversion().await;
        self.verify_exact_selection().await;
    }

    async fn verify_number_conversion(&self) {
        self.client
            .expect_error(
                "convert_number",
                json!({
                    "project_id":self.project_id,"text":"0x10","size":4
                }),
            )
            .await;
    }

    async fn verify_exact_selection(&self) {
        let program = format!("/{}", self.program_name);
        let selected = self
            .client
            .call(
                "program_session",
                json!({"operation":"switch_program",
                    "project_id":self.project_id, "program":program
                }),
            )
            .await;
        assert_eq!(selected["success"], true);
        assert_eq!(selected["path"], program);
        self.verify_active_file_protections(&program).await;
    }

    async fn verify_active_file_protections(&self, program: &str) {
        self.client
            .expect_error(
                "program_session",
                json!({"operation":"switch_program",
                    "project_id":self.project_id,"program":"fixture"}),
            )
            .await;
        self.client
            .expect_error(
                "project_file_delete",
                json!({"operation":"delete_file",
                    "project_id":self.project_id,"filePath":program}),
            )
            .await;
    }

    async fn verify_native_projection(&self, semantic: &Value) {
        let native_client = JavaMcpClient::connect(JavaEndpoint::NativeGhidra).await;
        let tools = native_client.session.peer().list_all_tools().await.unwrap();
        verify_native_catalog(&tools);
        let response = native_client
            .invoke(
                "list_functions",
                json!({
                    "project_id":self.project_id, "program":self.program_name
                }),
            )
            .await;
        assert_ne!(response.is_error, Some(true));
        verify_native_action_equivalence(&response.structured_content.unwrap(), semantic);
        println!("Native and semantic MCP views share the same project session");
        native_client.close().await;
    }

    pub(super) async fn verify_semantic_analysis(&self) -> String {
        let actions = self
            .client
            .call(
                "query_actions",
                json!({
                    "kind":"list","limit":1000,
                    "project_id":self.project_id, "program":self.program_name
                }),
            )
            .await;
        self.verify_native_projection(&actions).await;
        self.verify_action_counts(&actions).await;
        let address = self.find_main_address(&actions);
        self.verify_behavior(&address).await;
        self.verify_documentation_score(&address).await;
        address
    }

    fn find_main_address(&self, inventory: &Value) -> String {
        inventory["actions"]
            .as_array()
            .expect("action inventory")
            .iter()
            .find(|action| action["name"] == "main")
            .expect("main must be analyzed")["address"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn verify_action_counts(&self, inventory: &Value) {
        let count = self
            .client
            .call(
                "query_actions",
                json!({"kind":"count","project_id":self.project_id,"program":self.program_name}),
            )
            .await;
        let enhanced = self.list_enhanced_actions().await;
        let observed = inventory["actions"].as_array().unwrap().len();
        assert!(count["action_count"].as_u64().unwrap() >= observed as u64);
        assert_eq!(enhanced["actions"].as_array().unwrap().len(), observed);
    }

    async fn list_enhanced_actions(&self) -> Value {
        self.client
            .call(
                "query_actions",
                json!({"kind":"list","project_id":self.project_id,
                "program":self.program_name,"offset":0,"limit":1000}),
            )
            .await
    }

    async fn verify_behavior(&self, address: &str) {
        let target = json!({"operation":"get_high_level_behavior_view",
            "project_id":self.project_id,"program":self.program_name,
            "action":address,"timeout":15});
        let body = self.client.call("action_behavior", target).await;
        println!("High level: {body}");
        assert!(body.to_string().contains("main"));
        self.verify_action_navigation(address).await;
    }

    async fn verify_action_navigation(&self, address: &str) {
        self.read_action_ir(address).await;
        self.read_inbound_links(address).await;
    }

    async fn read_action_ir(&self, address: &str) {
        self.client
            .call(
                "action_read",
                json!({"operation":"get_action_pcode",
                    "project_id":self.project_id,
                    "program":self.program_name,
                    "action_address":address
                }),
            )
            .await;
    }

    async fn read_inbound_links(&self, address: &str) {
        self.client
            .call(
                "query_action_links",
                json!({
                    "project_id":self.project_id, "program":self.program_name,
                    "direction":"inbound", "action":address
                }),
            )
            .await;
    }

    async fn verify_documentation_score(&self, address: &str) {
        let result = self
            .client
            .call(
                "action_quality_read",
                json!({"operation":"measure_action_documentation",
                    "project_id":self.project_id,"program":self.program_name,
                    "addresses":address,"compact":true
                }),
            )
            .await;
        assert_eq!(result["results"].as_array().unwrap().len(), 1);
        assert!(result["results"][0]["effective_score"].is_number());
        println!("Control Panel semantic coverage contract passed");
    }

    pub(super) async fn wait_for_job(
        &self,
        id: &str,
        timeout: Duration,
        interval: Duration,
    ) -> Value {
        tokio::time::timeout(timeout, async {
            loop {
                let status = self
                    .client
                    .call("job_query", json!({"operation":"job_status","job_id":id}))
                    .await;
                if status["terminal"] == true {
                    break status;
                }
                tokio::time::sleep(interval).await;
            }
        })
        .await
        .unwrap()
    }

    pub(super) async fn verify_managed_jobs(&self, address: &str) {
        if public_tool(&self.tools, "behavior_job") {
            self.verify_behavior_job(address).await;
        }
        if public_tool(&self.tools, "start_managed_script_job") {
            self.verify_inline_script_job().await;
        }
        if public_tool(&self.tools, "start_managed_script_job") {
            self.verify_stored_script_job().await;
        }
    }

    async fn start_managed_job(&self, name: &'static str, args: &Value, id: &str) {
        let (public, projected) = self.managed_request(name, args.clone());
        let started = self.client.call(public, projected).await;
        assert_eq!(started["job_id"], id);
    }

    fn managed_request(&self, name: &str, mut input: Value) -> (&'static str, Value) {
        let kind = match name {
            "start_script_job" => "inline",
            "start_stored_script_job" => "stored",
            "start_behavior_job" => {
                input["operation"] = json!("start_behavior_job");
                return ("behavior_job", input);
            }
            _ => panic!("Unmapped managed job fixture operation"),
        };
        let mut source = json!({"kind":kind});
        if kind == "inline" {
            source["code"] = input.as_object_mut().unwrap().remove("code").unwrap();
        } else {
            for field in ["script_name", "source_sha256"] {
                source[field] = input.as_object_mut().unwrap().remove(field).unwrap();
            }
        }
        input["source"] = source;
        ("start_managed_script_job", input)
    }

    async fn read_job_output(&self, id: &str) -> Value {
        self.client
            .call(
                "job_query",
                json!({"operation":"job_read","job_id":id,"cursor":0}),
            )
            .await
    }

    async fn verify_behavior_job(&self, address: &str) {
        let id = Uuid::new_v4().to_string();
        let args = json!({"job_id":id, "project_id":self.project_id, "program":self.program_name,
            "actions":address, "timeout_seconds":15});
        self.start_managed_job("start_behavior_job", &args, &id)
            .await;
        let status = self
            .wait_for_job(&id, Duration::from_secs(30), Duration::from_millis(50))
            .await;
        assert_eq!(status["state"], "succeeded", "{status}");
        let result = self.read_job_output(&id).await;
        assert!(result["output"].as_str().unwrap().contains("main"));
        assert_eq!(
            self.client
                .call(
                    "behavior_job",
                    self.managed_request("start_behavior_job", args).1
                )
                .await["state"],
            "succeeded"
        );
        println!("Managed behavior job MCP contract passed");
    }

    async fn verify_inline_script_job(&self) {
        let id = Uuid::new_v4().to_string();
        let args = json!({"job_id":id,"project_id":self.project_id,"program":self.program_name,
            "code":"println(\"ANALYZER_G_MANAGED_JOB_OK\");","timeout_seconds":45});
        self.start_managed_job("start_script_job", &args, &id).await;
        self.assert_inline_script_output(&id).await;
        assert_eq!(
            self.client
                .call(
                    "start_managed_script_job",
                    self.managed_request("start_script_job", args).1
                )
                .await["state"],
            "succeeded"
        );
        println!("Managed inline Java script MCP contract passed");
    }

    async fn assert_inline_script_output(&self, id: &str) {
        let status = self
            .wait_for_job(id, Duration::from_secs(55), Duration::from_millis(100))
            .await;
        let result = self.read_job_output(id).await;
        assert_eq!(status["state"], "succeeded", "{status}: {result}");
        assert!(
            result["output"]
                .as_str()
                .unwrap()
                .contains("ANALYZER_G_MANAGED_JOB_OK")
        );
    }

    async fn verify_stored_script_job(&self) {
        self.store_fixture_script();
        let listed = self
            .client
            .call(
                "script_source",
                json!({"operation":"list_scripts","project_id":self.project_id}),
            )
            .await;
        assert_eq!(listed["count"], 1);
        let script = self
            .client
            .call(
                "script_source",
                json!({"operation":"read_analysis_script",
                    "project_id":self.project_id,"script_name":"Review.java"
                }),
            )
            .await;
        let digest = script["source_sha256"].as_str().unwrap().to_owned();
        assert_eq!(listed["scripts"][0]["source_sha256"], digest);
        self.execute_stored_script(&digest).await;
    }

    fn store_fixture_script(&self) {
        let workspace =
            std::env::var("ANALYZER_G_TEST_WORKSPACE").expect("test workspace required");
        let root = std::path::Path::new(&workspace);
        assert_eq!(root.file_name().unwrap(), "workspace");
        let dir = root.join("analysis-scripts").join(&self.project_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Review.java"),
            "println(\"ANALYZER_G_STORED_OK\");",
        )
        .unwrap();
    }

    async fn execute_stored_script(&self, digest: &str) {
        let id = Uuid::new_v4().to_string();
        let args = json!({"job_id":id,"project_id":self.project_id,"program":self.program_name,
            "script_name":"Review.java","source_sha256":digest,"timeout_seconds":45});
        self.start_managed_job("start_stored_script_job", &args, &id)
            .await;
        let status = self
            .wait_for_job(&id, Duration::from_secs(55), Duration::from_millis(100))
            .await;
        self.verify_stored_output(&id, digest, &status).await;
        self.assert_stored_job_replay(args).await;
        println!("Stored script source, managed execution and output retention checks passed");
    }

    async fn assert_stored_job_replay(&self, args: Value) {
        assert_eq!(
            self.client
                .call(
                    "start_managed_script_job",
                    self.managed_request("start_stored_script_job", args).1
                )
                .await["output_discarded"],
            true
        );
        let list = self
            .client
            .call(
                "job_query",
                json!({"operation":"job_list","project_id":self.project_id}),
            )
            .await;
        assert!(list["count"].as_u64().unwrap() >= 3);
    }

    async fn verify_stored_output(&self, id: &str, digest: &str, status: &Value) {
        let result = self
            .client
            .call("job_query", json!({"operation":"job_read","job_id":id}))
            .await;
        assert_eq!(status["state"], "succeeded", "{status}: {result}");
        assert_eq!(status["script_source"]["source_sha256"], digest);
        assert!(
            result["output"]
                .as_str()
                .unwrap()
                .contains("ANALYZER_G_STORED_OK")
        );
        self.discard_stored_output(id, status).await;
    }

    async fn discard_stored_output(&self, id: &str, status: &Value) {
        let discarded = self
            .client
            .call(
                "job_control",
                json!({"operation":"job_discard_output",
                    "job_id":id, "output_sha256":status["output_sha256"]
                }),
            )
            .await;
        assert_eq!(discarded["output_discarded"], true);
    }

    pub(super) async fn verify_annotations(&self, address: &str) {
        let marker = "Rust Analyzer-G acceptance annotation";
        self.verify_annotation_dry_run(address, marker).await;
        self.verify_batch_annotation(address, marker).await;
        self.persist_annotation(address, marker).await;
    }

    pub(super) async fn verify_evidence(&self, address: &str) {
        let original = self.read_function_evidence(address).await;
        assert_eq!(original["managed"], false);
        let old = original["raw_name"].as_str().expect("native function name");
        let guess = self
            .write_function_evidence(
                address,
                old,
                "fixture_entry_probe",
                "hypothesis",
                "manual",
                "disposable:java-acceptance",
            )
            .await;
        assert_eq!(guess["annotation"]["confidence"], "hypothesis");
        assert_eq!(
            guess["annotation"]["raw_name"],
            "fixture_entry_probe__GUESS"
        );
        self.persist_and_reopen().await;
        let saved = self.read_function_evidence(address).await;
        assert_eq!(saved["name"], "fixture_entry_probe");
        assert_eq!(saved["confidence"], "hypothesis");
        let likely = self
            .write_function_evidence(
                address,
                "fixture_entry_probe__GUESS",
                "fixture_entry_probe",
                "strong_hypothesis",
                "static",
                "disassembly:fixture",
            )
            .await;
        assert_eq!(
            likely["annotation"]["raw_name"],
            "fixture_entry_probe__LIKELY"
        );
        self.persist_and_reopen().await;
        let final_read = self.read_function_evidence(address).await;
        assert_eq!(final_read["name"], "fixture_entry_probe");
        assert_eq!(final_read["confidence"], "strong_hypothesis");
        self.reject_unverified_traced(address).await;
    }

    async fn read_function_evidence(&self, address: &str) -> Value {
        self.client
            .call(
                "read_action_evidence",
                json!({
                    "project_id":self.project_id,"program":self.program_name,"address":address
                }),
            )
            .await
    }

    async fn write_function_evidence(
        &self,
        address: &str,
        old: &str,
        name: &str,
        confidence: &str,
        kind: &str,
        reference: &str,
    ) -> Value {
        self.client.call("annotate_action",json!({
            "project_id":self.project_id,"program":self.program_name,
            "address":address,"expected_native_name":old,"name":name,
            "description":"Fixture verified description persisted across native save/reopen.",
            "confidence":confidence,"evidence":{"kind":kind,"reference":reference},
            "replace_existing_comment":true
        })).await
    }

    async fn persist_and_reopen(&self) {
        self.client
            .call(
                "program_save",
                json!({"operation":"save_program",
            "project_id":self.project_id,"program":self.program_name}),
            )
            .await;
        self.client
            .call(
                "project_session",
                json!({"operation":"close_project",
            "project_id":self.project_id}),
            )
            .await;
        self.reopen_project_program().await;
    }

    async fn reject_unverified_traced(&self, address: &str) {
        self.client
            .expect_error(
                "annotate_action",
                json!({
                    "project_id":self.project_id,"program":self.program_name,
                    "address":address,"expected_native_name":"fixture_entry_probe__LIKELY",
                    "name":"fixture_entry_probe","description":"Not proof",
                    "confidence":"proven",
                    "evidence":{"kind":"runtime_trace","reference":"unverified:fixture"}
                }),
            )
            .await;
        let current = self.read_function_evidence(address).await;
        assert_eq!(current["confidence"], "strong_hypothesis");
    }

    fn comment_write(&self, kind: &str, request: Value) -> Value {
        let mut request = request;
        request["kind"] = json!(kind);
        request
    }

    async fn verify_annotation_dry_run(&self, address: &str, marker: &str) {
        let request = json!({
            "project_id":self.project_id,"program":self.program_name,"address":address,
            "type":"plate","comment":marker,"dry_run":true
        });
        let result = self
            .client
            .call("edit_annotations", self.comment_write("single", request))
            .await;
        assert_eq!(result["dry_run"], true);
        self.assert_comment_absent(address, marker).await;
    }

    async fn verify_batch_annotation(&self, address: &str, marker: &str) {
        let schema = self
            .tools
            .iter()
            .find(|tool| tool.name == "edit_annotations")
            .unwrap();
        assert!(
            schema.input_schema["properties"]["kind"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("batch"))
        );
        let preview = self.annotation_batch(address, marker, AnnotationIntent::Preview);
        let result = self
            .client
            .call("edit_annotations", self.comment_write("batch", preview))
            .await;
        assert_eq!(result["dry_run"], true);
        self.assert_comment_absent(address, marker).await;
        self.apply_batch_annotation(address, marker).await;
    }

    fn annotation_batch(&self, address: &str, marker: &str, intent: AnnotationIntent) -> Value {
        json!({
            "project_id":self.project_id, "program":self.program_name, "address":address,
            "plate_comment":marker, "dry_run":intent.is_preview()
        })
    }

    async fn apply_batch_annotation(&self, address: &str, marker: &str) {
        let commit = self.annotation_batch(address, marker, AnnotationIntent::Commit);
        self.client
            .call("edit_annotations", self.comment_write("batch", commit))
            .await;
        self.assert_comment_present(address, marker).await;
        let clear = self.annotation_batch(address, "", AnnotationIntent::Commit);
        self.client
            .call("edit_annotations", self.comment_write("batch", clear))
            .await;
        self.assert_comment_absent(address, marker).await;
    }

    async fn comment(&self, address: &str) -> Value {
        self.client
            .call(
                "query_annotations",
                json!({
                    "kind":"single","project_id":self.project_id,
                    "program":self.program_name,"address":address
                }),
            )
            .await
    }

    async fn assert_comment_present(&self, address: &str, marker: &str) {
        let comment = self.comment(address).await;
        assert!(
            comment.to_string().contains(marker),
            "saved annotation not restored"
        );
    }

    async fn assert_comment_absent(&self, address: &str, marker: &str) {
        let comment = self.comment(address).await;
        assert!(
            !comment.to_string().contains(marker),
            "dry run or empty plate committed"
        );
    }

    async fn persist_annotation(&self, address: &str, marker: &str) {
        let request = json!({
            "project_id":self.project_id, "program":self.program_name,
            "address":address, "type":"plate", "comment":marker, "dry_run":false
        });
        self.client
            .call("edit_annotations", self.comment_write("single", request))
            .await;
        self.client
            .call(
                "program_save",
                json!({"operation":"save_program",
                    "project_id":self.project_id,"program":self.program_name
                }),
            )
            .await;
        self.client
            .call(
                "project_session",
                json!({"operation":"close_project","project_id":self.project_id}),
            )
            .await;
        self.reopen_project_program().await;
        self.assert_comment_present(address, marker).await;
    }

    async fn reopen_project_program(&self) {
        self.client
            .call(
                "project_session",
                json!({"operation":"open_project","project_id":self.project_id}),
            )
            .await;
        self.client
            .open_program(&self.project_id, &self.program_name)
            .await;
    }

    pub(super) async fn finish(self) {
        self.client
            .call(
                "project_session",
                json!({"operation":"close_project","project_id":self.project_id}),
            )
            .await;
        self.client.close().await;
        println!("Real Java project, behavior, IR, dry-run, save and reopen checks passed");
    }
}
