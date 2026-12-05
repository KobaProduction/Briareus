//! Opt-in acceptance against an isolated, pre-created native Ghidra test project.
//! Do not point this test at production or an analyst's project.
use std::time::Duration;

use rmcp::{
    ServiceExt,
    model::CallToolRequestParams,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};

#[tokio::test]
#[ignore = "requires an explicitly provisioned disposable Java worker and Rust Analyzer-G"]
async fn real_java_project_roundtrip() {
    let url = std::env::var("ANALYZER_G_TEST_MCP_URL").expect("test endpoint is required");
    let parsed = reqwest::Url::parse(&url).unwrap();
    assert!(matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    let name = std::env::var("ANALYZER_G_TEST_PROJECT").expect("test project name");
    assert!(name.starts_with("analyzer_g_acceptance_"));
    let program = std::env::var("ANALYZER_G_TEST_PROGRAM").expect("test program");
    let transport = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(url).reinit_on_expired_session(false),
    );
    let mut client = ().serve(transport).await.unwrap();
    let tools = client.peer().list_all_tools().await.unwrap();
    println!("Actual public catalog: {} tools", tools.len());
    if std::env::var_os("ANALYZER_G_TEST_CATALOG").is_some() {
        println!("CATALOG_JSON={}", serde_json::to_string(&tools).unwrap());
    }
    assert!(
        !tools
            .iter()
            .any(|t| t.name == "run_analysis_script_inline" || t.name == "run_analysis_script")
    );
    if let Some(tool) = tools.iter().find(|t| t.name == "list_scripts") {
        assert!(
            tool.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "project_id")
        );
    }
    for name in [
        "list_actions",
        "get_high_level_behavior_view",
        "get_action_ir",
        "set_annotation",
        "get_comment",
        "save_program",
        "open_project_program",
        "get_inbound_action_links",
        "list_data_types",
    ] {
        assert!(tools.iter().any(|tool| tool.name == name), "missing {name}");
    }
    let call = async |name: &'static str, args: Value| {
        let response = client
            .peer()
            .call_tool(
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_ne!(
            response.is_error,
            Some(true),
            "{name}: {:?}",
            response.content
        );
        response.structured_content.unwrap_or_else(|| {
            let text = response.content[0]
                .as_text()
                .expect("text result")
                .text
                .clone();
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        })
    };
    if std::env::var("ANALYZER_G_TEST_CREATE_FIXTURE").as_deref() == Ok("1") {
        assert_eq!(
            call("list_projects", json!({"query":name})).await["count"],
            0
        );
        let created = call("create_project", json!({"name":name})).await;
        let id = created["project_id"].as_str().unwrap();
        let imported = call(
            "import_workspace_file",
            json!({"project_id":id,"workspace_path":program,"auto_analyze":true}),
        )
        .await;
        assert_eq!(imported["result"]["success"], true);
        call("release_project_session", json!({"project_id":id})).await;
    }
    if tools.iter().any(|tool| tool.name == "create_project") {
        let created_name = format!("{name}_lifecycle");
        let created = call("create_project", json!({"name":created_name})).await;
        let created_id = created["project_id"].as_str().unwrap();
        assert_eq!(created["session"], "active");
        let index = created["worker_index"].as_u64().unwrap();
        let duplicate = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("create_project")
                    .with_arguments(json!({"name":created_name}).as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(duplicate.is_error, Some(true));
        assert_eq!(
            call("project_session_info", json!({"project_id":created_id})).await["session"],
            "active"
        );
        let disabled = call(
            "set_worker_enabled",
            json!({"worker_index":index,"enabled":false}),
        )
        .await;
        assert_eq!(disabled["enabled"], false);
        assert_eq!(
            call("project_session_info", json!({"project_id":created_id})).await["session"],
            "available"
        );
        let queued = call("clear_worker_queue", json!({"worker_index":index})).await;
        assert_eq!(queued["cancelled_total"], 0);
        call(
            "set_worker_enabled",
            json!({"worker_index":index,"enabled":true}),
        )
        .await;
        call("open_project", json!({"project_id":created_id})).await;
        call("release_project_session", json!({"project_id":created_id})).await;
        assert_eq!(
            call("project_session_info", json!({"project_id":created_id})).await["session"],
            "available"
        );
        call("open_project", json!({"project_id":created_id})).await;
        let deleted = call("delete_project", json!({"project_id":created_id})).await;
        assert_eq!(deleted["deleted"], true);
        assert_eq!(
            call("list_projects", json!({"query":created_name})).await["count"],
            0
        );
        println!(
            "Native create, duplicate rejection, worker enable/disable, release and delete checks passed"
        );
    }
    if tools
        .iter()
        .any(|tool| tool.name == "project_session_settings")
    {
        let settings = call("project_session_settings", json!({})).await;
        assert!(settings["idle_timeout_seconds"].is_number());
        let initial = settings["idle_timeout_seconds"].clone();
        assert_eq!(
            call(
                "set_project_idle_timeout",
                json!({"idle_timeout_seconds":60})
            )
            .await["idle_timeout_seconds"],
            60.0
        );
        assert_eq!(
            call(
                "set_project_idle_timeout",
                json!({"idle_timeout_seconds":initial})
            )
            .await["idle_timeout_seconds"],
            initial
        );
        println!("Persistent session settings MCP contract passed");
    }
    let projects = call("list_projects", json!({"query":name})).await;
    assert_eq!(projects["count"], 1);
    let id = projects["projects"][0]["project_id"].as_str().unwrap();
    let opened = call("open_project", json!({"project_id":id})).await;
    assert_eq!(opened["session"], "active");
    call(
        "open_project_program",
        json!({"project_id":id,"path":format!("/{program}"),"auto_analyze":false}),
    )
    .await;
    let active = call("list_active_programs", json!({"project_id":id})).await;
    println!("Open programs: {}", active);
    for utility in ["health", "check_connection", "get_version", "mcp_schema"] {
        let response = call(utility, json!({"project_id":id})).await;
        assert!(!response.is_null(), "{utility}");
    }
    let conversion = call(
        "convert_number",
        json!({"project_id":id,"text":"0x10","size":4}),
    )
    .await;
    assert!(conversion.to_string().contains("16"), "{conversion}");
    let switched = call(
        "switch_program",
        json!({"project_id":id,"program":format!("/{program}")}),
    )
    .await;
    assert_eq!(switched["success"], true);
    assert_eq!(switched["path"], format!("/{program}"));
    for (tool, args) in [
        (
            "switch_program",
            json!({"project_id":id,"program":"fixture"}),
        ),
        (
            "delete_file",
            json!({"project_id":id,"filePath":format!("/{program}")}),
        ),
    ] {
        let rejected = client
            .peer()
            .call_tool(
                CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(
            rejected.is_error,
            Some(true),
            "{tool}: {:?}",
            rejected.content
        );
    }
    println!("Native utility, exact program selection and open-file protection passed");
    let functions = call("list_actions", json!({"project_id":id,"program":program})).await;
    let mut raw_client = ()
        .serve(StreamableHttpClientTransport::with_client(
            reqwest::Client::new(),
            StreamableHttpClientTransportConfig::with_uri(
                std::env::var("GHIDRA_TEST_MCP_URL").expect("Ghidra Hand endpoint is required"),
            )
            .reinit_on_expired_session(false),
        ))
        .await
        .unwrap();
    let raw_tools = raw_client.peer().list_all_tools().await.unwrap();
    assert!(raw_tools.iter().any(|t| t.name == "list_functions"));
    assert!(
        !raw_tools
            .iter()
            .any(|t| t.name == "list_actions" || t.name.starts_with("artifact_stage_"))
    );
    let response = raw_client
        .peer()
        .call_tool(
            CallToolRequestParams::new("list_functions").with_arguments(
                json!({"project_id":id,"program":program})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(response.is_error, Some(true));
    let native = response.structured_content.unwrap();
    let raw_actions = native["functions"].as_array().unwrap();
    let semantic = functions["actions"].as_array().unwrap();
    assert_eq!(raw_actions.len(), semantic.len());
    for (a, b) in raw_actions.iter().zip(semantic) {
        assert_eq!(a["address"], b["address"]);
        assert_eq!(a["name"], b["name"]);
    }
    println!("Native and semantic MCP views share the same project session");
    let _ = raw_client.close_with_timeout(Duration::from_secs(2)).await;
    let count = call(
        "get_action_count",
        json!({"project_id":id,"program":program}),
    )
    .await;
    let listing = call(
        "list_actions_enhanced",
        json!({"project_id":id,"program":program,"offset":0,"limit":10000}),
    )
    .await;
    // The total manager count may include functions not enumerated by
    // getFunctions(true). The panel must preserve the native total and
    // sample only addresses actually returned by the listing.
    assert!(
        count["action_count"].as_u64().unwrap()
            >= functions["actions"].as_array().unwrap().len() as u64
    );
    assert_eq!(
        listing["actions"].as_array().unwrap().len(),
        functions["actions"].as_array().unwrap().len()
    );
    let actions = functions["actions"].as_array().expect("action inventory");
    let action = actions
        .iter()
        .find(|action| action["name"] == "main")
        .expect("main must be analyzed");
    let address = action["address"].as_str().unwrap();
    let body = call(
        "get_high_level_behavior_view",
        json!({"project_id":id,"program":program,"action":address,"timeout":15}),
    )
    .await;
    println!("High level: {}", body);
    assert!(body.to_string().contains("main"));
    let _ = call(
        "get_action_ir",
        json!({"project_id":id,"program":program,"action_address":address}),
    )
    .await;
    let _ = call(
        "get_inbound_action_links",
        json!({"project_id":id,"program":program,"action":address}),
    )
    .await;
    let scores = call(
        "measure_action_documentation",
        json!({"project_id":id,"program":program,"addresses":address,"compact":true}),
    )
    .await;
    assert_eq!(scores["results"].as_array().unwrap().len(), 1);
    assert!(scores["results"][0]["effective_score"].is_number());
    println!("Control Panel semantic coverage contract passed");
    if tools.iter().any(|tool| tool.name == "start_behavior_job") {
        let job = uuid::Uuid::new_v4().to_string();
        let args = json!({"job_id":job,"project_id":id,"program":program,"actions":address,"timeout_seconds":15});
        assert_eq!(
            call("start_behavior_job", args.clone()).await["job_id"],
            job
        );
        let final_state = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let state = call("job_status", json!({"job_id":job})).await;
                if state["terminal"] == true {
                    break state;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(final_state["state"], "succeeded", "{final_state}");
        let result = call("job_read", json!({"job_id":job,"cursor":0})).await;
        assert!(result["output"].as_str().unwrap().contains("main"));
        assert_eq!(call("start_behavior_job", args).await["state"], "succeeded");
        println!("Managed behavior job MCP contract passed");
    }
    if tools.iter().any(|tool| tool.name == "start_script_job") {
        let job = uuid::Uuid::new_v4().to_string();
        let args = json!({"job_id":job,"project_id":id,"program":program,
            "code":"println(\"ANALYZER_G_MANAGED_JOB_OK\");","timeout_seconds":45});
        assert_eq!(call("start_script_job", args.clone()).await["job_id"], job);
        let final_state = tokio::time::timeout(Duration::from_secs(55), async {
            loop {
                let state = call("job_status", json!({"job_id":job})).await;
                if state["terminal"] == true {
                    break state;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        let result = call("job_read", json!({"job_id":job,"cursor":0})).await;
        assert_eq!(final_state["state"], "succeeded", "{final_state}: {result}");
        assert!(
            result["output"]
                .as_str()
                .unwrap()
                .contains("ANALYZER_G_MANAGED_JOB_OK")
        );
        assert_eq!(call("start_script_job", args).await["state"], "succeeded");
        println!("Managed inline Java script MCP contract passed");
    }
    if tools
        .iter()
        .any(|tool| tool.name == "start_stored_script_job")
    {
        let workspace =
            std::env::var("ANALYZER_G_TEST_WORKSPACE").expect("test workspace required");
        let root = std::path::Path::new(&workspace);
        assert_eq!(root.file_name().unwrap(), "workspace");
        let dir = root.join("analysis-scripts").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Review.java"),
            "println(\"ANALYZER_G_STORED_OK\");",
        )
        .unwrap();
        let listed = call("list_scripts", json!({"project_id":id})).await;
        assert_eq!(listed["count"], 1);
        let source = call(
            "read_analysis_script",
            json!({"project_id":id,"script_name":"Review.java"}),
        )
        .await;
        let digest = source["source_sha256"].as_str().unwrap();
        assert_eq!(listed["scripts"][0]["source_sha256"], digest);
        let job = uuid::Uuid::new_v4().to_string();
        let args = json!({"job_id":job,"project_id":id,"program":program,"script_name":"Review.java","source_sha256":digest,"timeout_seconds":45});
        assert_eq!(
            call("start_stored_script_job", args.clone()).await["job_id"],
            job
        );
        let status = tokio::time::timeout(Duration::from_secs(55), async {
            loop {
                let value = call("job_status", json!({"job_id":job})).await;
                if value["terminal"] == true {
                    break value;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        let read = call("job_read", json!({"job_id":job})).await;
        assert_eq!(status["state"], "succeeded", "{status}: {read}");
        assert_eq!(status["script_source"]["source_sha256"], digest);
        assert!(
            read["output"]
                .as_str()
                .unwrap()
                .contains("ANALYZER_G_STORED_OK")
        );
        let discarded = call(
            "job_discard_output",
            json!({"job_id":job,"output_sha256":status["output_sha256"]}),
        )
        .await;
        assert_eq!(discarded["output_discarded"], true);
        assert_eq!(
            call("start_stored_script_job", args).await["output_discarded"],
            true
        );
        assert!(
            call("job_list", json!({"project_id":id})).await["count"]
                .as_u64()
                .unwrap()
                >= 3
        );
        println!("Stored script source, managed execution and output retention checks passed");
    }
    let marker = "Rust Analyzer-G acceptance annotation";
    let args = json!({"project_id":id,"program":program,"address":address,"type":"plate","comment":marker,"dry_run":true});
    let dry = call("set_annotation", args.clone()).await;
    assert_eq!(dry["dry_run"], true);
    let read = call(
        "get_comment",
        json!({"project_id":id,"program":program,"action":address}),
    )
    .await;
    assert!(!read.to_string().contains(marker), "dry run committed");
    let batch_tool = tools
        .iter()
        .find(|tool| tool.name == "batch_set_comments")
        .unwrap();
    assert_eq!(
        batch_tool.input_schema["properties"]["behavior_annotations"]["default"],
        json!([])
    );
    let batch = json!({"project_id":id,"program":program,"address":address,"plate_comment":marker,"dry_run":true});
    let dry = call("batch_set_comments", batch.clone()).await;
    assert_eq!(dry["dry_run"], true);
    let read = call(
        "get_comment",
        json!({"project_id":id,"program":program,"action":address}),
    )
    .await;
    assert!(
        !read.to_string().contains(marker),
        "batch dry run committed"
    );
    let mut batch = batch;
    batch["dry_run"] = json!(false);
    call("batch_set_comments", batch.clone()).await;
    let read = call(
        "get_comment",
        json!({"project_id":id,"program":program,"action":address}),
    )
    .await;
    assert!(read.to_string().contains(marker));
    batch["plate_comment"] = json!("");
    call("batch_set_comments", batch).await;
    let read = call(
        "get_comment",
        json!({"project_id":id,"program":program,"action":address}),
    )
    .await;
    assert!(
        !read.to_string().contains(marker),
        "explicit empty plate was discarded"
    );
    let mut args = args;
    args["dry_run"] = json!(false);
    call("set_annotation", args).await;
    call("save_program", json!({"project_id":id,"program":program})).await;
    call("close_project", json!({"project_id":id})).await;
    call("open_project", json!({"project_id":id})).await;
    call(
        "open_project_program",
        json!({"project_id":id,"path":format!("/{program}"),"auto_analyze":false}),
    )
    .await;
    let read = call(
        "get_comment",
        json!({"project_id":id,"program":program,"action":address}),
    )
    .await;
    assert!(
        read.to_string().contains(marker),
        "saved annotation not restored"
    );
    if let Ok(workspace) = std::env::var("ANALYZER_G_TEST_WORKSPACE") {
        use sha2::{Digest, Sha256};
        let root = std::path::Path::new(&workspace);
        assert!(root.file_name().unwrap() == "workspace");
        for name in [
            "import_workspace_file",
            "import_workspace_program",
            "export_program_to_workspace",
            "archive_project_to_workspace",
        ] {
            assert!(tools.iter().any(|tool| tool.name == name), "missing {name}");
        }
        let source = std::fs::read(root.join("input.elf")).unwrap();
        assert!(
            source.len() > 1024 * 1024,
            "fixture must exercise multiple chunks"
        );
        let input = call(
            "import_workspace_file",
            json!({"project_id":id,"workspace_path":"input.elf","auto_analyze":true}),
        )
        .await;
        assert_eq!(
            input["sha256"],
            Sha256::digest(&source)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        assert_eq!(input["transfer_method"], "native_rest_stage");
        assert_eq!(input["transfer_cleanup_error"], "");
        assert_eq!(input["result"]["success"], true);
        let active = call("list_active_programs", json!({"project_id":id})).await;
        let other = active["programs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] != program)
            .expect("second independently imported program");
        let other_name = other["name"].as_str().unwrap();
        let merged = call(
            "merge_program_documentation",
            json!({"project_id":id,"source":program,"target":other_name,"dry_run":true}),
        )
        .await;
        assert_eq!(merged["dry_run"], true, "{merged}");
        let exported = call(
            "export_program_to_workspace",
            json!({"project_id":id,"program_name":program,"workspace_path":"exports/fixture.gzf"}),
        )
        .await;
        let packed = std::fs::read(root.join("exports/fixture.gzf")).unwrap();
        assert_eq!(exported["size_bytes"], packed.len());
        assert_eq!(
            exported["sha256"],
            Sha256::digest(&packed)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        assert_eq!(exported["source_deleted"], true);
        let existing = client.peer().call_tool(CallToolRequestParams::new("export_program_to_workspace")
            .with_arguments(json!({"project_id":id,"program_name":program,"workspace_path":"exports/fixture.gzf"}).as_object().unwrap().clone())).await.unwrap();
        assert_eq!(existing.is_error, Some(true));
        assert_eq!(
            std::fs::read(root.join("exports/fixture.gzf")).unwrap(),
            packed
        );
        let imported = call("import_workspace_program",json!({"project_id":id,"workspace_path":"exports/fixture.gzf","target_name":"fixture_copy"})).await;
        assert_eq!(imported["transfer_cleanup_error"], "");
        assert_eq!(imported["result"]["success"], true);
        for path in ["/move-fixture", "/move-target"] {
            call(
                "create_folder",
                json!({"project_id":id,"program":program,"path":path}),
            )
            .await;
        }
        let moved = call(
            "move_file",
            json!({"project_id":id,"filePath":"/fixture_copy","destFolder":"/move-fixture"}),
        )
        .await;
        assert_eq!(moved["to"], "/move-fixture/fixture_copy", "{moved}");
        let moved = call(
            "move_folder",
            json!({"project_id":id,"sourcePath":"/move-fixture","destPath":"/move-target"}),
        )
        .await;
        assert_eq!(moved["to"], "/move-target/move-fixture", "{moved}");
        let files = call(
            "list_project_files",
            json!({"project_id":id,"folder":"/move-target/move-fixture"}),
        )
        .await;
        assert!(files.to_string().contains("fixture_copy"), "{files}");
        let deleted = call(
            "delete_file",
            json!({"project_id":id,"filePath":"/move-target/move-fixture/fixture_copy"}),
        )
        .await;
        assert_eq!(deleted["deleted"], true, "{deleted}");
        let files = call(
            "list_project_files",
            json!({"project_id":id,"folder":"/move-target/move-fixture"}),
        )
        .await;
        assert!(!files.to_string().contains("fixture_copy"), "{files}");
        println!(
            "Native documentation merge dry run, file/folder relocation and closed-file deletion passed"
        );
        let archive = call(
            "archive_project_to_workspace",
            json!({"project_id":id,"workspace_path":"exports/fixture.gar"}),
        )
        .await;
        let bytes = std::fs::read(root.join("exports/fixture.gar")).unwrap();
        assert_eq!(archive["size_bytes"], bytes.len());
        assert_eq!(
            archive["sha256"],
            Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        assert_eq!(archive["source_deleted"], true);
        let rejected = client
            .peer()
            .call_tool(
                CallToolRequestParams::new("import_workspace_file").with_arguments(
                    json!({"project_id":id,"workspace_path":"../fixture.c"})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
        let restored_name = format!("{name}_restored");
        // A collision is rejected before the native close; the old lease must survive.
        let collision = client.peer().call_tool(CallToolRequestParams::new("restore_workspace_project")
            .with_arguments(json!({"project_id":id,"workspace_path":"exports/fixture.gar","project_name":name}).as_object().unwrap().clone())).await.unwrap();
        assert_eq!(collision.is_error, Some(true));
        assert_eq!(
            call("project_session_info", json!({"project_id":id})).await["session"],
            "active"
        );
        let restored = call("restore_workspace_project",json!({"project_id":id,"workspace_path":"exports/fixture.gar","project_name":restored_name})).await;
        assert_eq!(restored["transfer_cleanup_error"], "");
        assert_eq!(restored["result"]["success"], true);
        let restored_id = restored["result"]["project_id"].as_str().unwrap();
        assert_ne!(restored_id, id);
        assert_eq!(
            call("project_session_info", json!({"project_id":id})).await["session"],
            "available"
        );
        assert_eq!(
            call("project_session_info", json!({"project_id":restored_id})).await["session"],
            "available"
        );
        call("open_project", json!({"project_id":restored_id})).await;
        call(
            "open_project_program",
            json!({"project_id":restored_id,"path":format!("/{program}"),"auto_analyze":false}),
        )
        .await;
        let restored_comment = call(
            "get_comment",
            json!({"project_id":restored_id,"program":program,"action":address}),
        )
        .await;
        assert!(
            restored_comment.to_string().contains(marker),
            "archive did not restore saved annotation"
        );
        call("close_project", json!({"project_id":restored_id})).await;
        call("open_project", json!({"project_id":id})).await;
        println!(
            "Native workspace ELF import, GZF export/reimport, GAR archive/restore, routing, no-clobber and traversal checks passed"
        );
    }
    call("close_project", json!({"project_id":id})).await;
    let _ = client.close_with_timeout(Duration::from_secs(2)).await;
    println!("Real Java project, behavior, IR, dry-run, save and reopen checks passed");
}
