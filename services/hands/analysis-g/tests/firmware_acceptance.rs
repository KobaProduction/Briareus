//! Explicit opt-in; use only fresh loopback workers and a disposable project.
use std::time::Duration;

use rmcp::{
    ServiceExt,
    model::CallToolRequestParams,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires isolated Java firmware-utils, Ghidra Hand and Analyzer-G"]
async fn real_firmware_job() {
    let url = std::env::var("ANALYZER_G_TEST_MCP_URL").unwrap();
    assert!(matches!(
        reqwest::Url::parse(&url).unwrap().host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    let root = std::path::PathBuf::from(std::env::var("ANALYZER_G_TEST_WORKSPACE").unwrap());
    let source = root.join("firmware.fv");
    let bytes = std::fs::read(&source).unwrap();
    assert!(!bytes.is_empty() && bytes.len() < 1024 * 1024);
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("analyzer_g_acceptance_firmware_{}", Uuid::new_v4().simple());
    let mut client = ()
        .serve(StreamableHttpClientTransport::with_client(
            reqwest::Client::new(),
            StreamableHttpClientTransportConfig::with_uri(url).reinit_on_expired_session(false),
        ))
        .await
        .unwrap();
    let tools = client.peer().list_all_tools().await.unwrap();
    let job_tool = tools
        .iter()
        .find(|t| t.name == "start_project_analysis_job")
        .unwrap();
    for field in ["firmware_workspace_path", "firmware_sha256"] {
        assert_eq!(job_tool.input_schema["properties"][field]["type"], "string");
    }
    assert_eq!(
        job_tool.input_schema["properties"]["apply_uefi_types"]["type"],
        "boolean"
    );
    assert!(!tools.iter().any(|t| t.name == "import_firmware_section"
        || t.name == "apply_firmware_uefi_types"
        || t.name == "propagate_firmware_table_types"
        || t.name == "discover_firmware_guids"
        || t.name.starts_with("artifact_stage_")));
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
            serde_json::from_str(&response.content[0].as_text().unwrap().text).unwrap()
        })
    };
    let project = call("create_project", json!({"name":name})).await;
    let id = project["project_id"].as_str().unwrap();
    let mut original_ids = std::collections::BTreeMap::new();
    let mut signatures = std::collections::BTreeMap::new();
    for repeat in [false, true] {
        let job = Uuid::new_v4().to_string();
        let args = json!({"job_id":job,"project_id":id,"firmware_workspace_path":"firmware.fv",
            "firmware_sha256":digest,"max_programs":2,"timeout_seconds":120,"apply_uefi_types":true,"propagate_uefi_tables":true,"discover_uefi_guids":true,"link_guid_candidates":true,"link_service_evidence":true,"export_c":true});
        call("start_project_analysis_job", args.clone()).await;
        let result = tokio::time::timeout(Duration::from_secs(240), async {
            loop {
                let v = call("job_status", json!({"job_id":job})).await;
                if v["terminal"] == true {
                    break v;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .expect("fixture job did not finish");
        let output = call(
            "job_read",
            json!({"job_id":job,"cursor":0,"max_bytes":65536}),
        )
        .await;
        println!("firmware job status: {result}; output: {output}");
        assert_eq!(result["state"], "succeeded", "{result}");
        assert_eq!(result["project_progress"]["firmware_imported"], 2);
        assert_eq!(result["project_progress"]["verified"], 2);
        assert_eq!(result["project_progress"]["uefi_typing_verified"], 2);
        assert_eq!(result["project_progress"]["uefi_table_verified"], 2);
        assert_eq!(result["project_progress"]["guid_discovery_verified"], 2);
        assert_eq!(
            result["project_progress"]["service_evidence_incomplete"],
            false
        );
        assert_eq!(result["project_progress"]["dispatch_incomplete"], false);
        assert_eq!(result["project_progress"]["export_incomplete"], 0);
        assert_eq!(
            result["project_progress"]["uefi_typing_changed"],
            if repeat { 0 } else { 2 }
        );
        assert_eq!(result["project_progress"]["uefi_typing_incomplete"], 0);
        assert_eq!(
            result["project_progress"]["firmware_reused"],
            if repeat { 2 } else { 0 }
        );
        assert_eq!(output["eof"], true);
        let rows: Vec<Value> = output["output"]
            .as_str()
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let modules: Vec<_> = rows
            .iter()
            .filter(|v| v["event"] == "firmware_section_verified")
            .collect();
        assert_eq!(modules.len(), 2);
        for module in modules {
            assert_eq!(module["native_inventory_reused"], true);
            let path = module["path"].as_str().unwrap().to_owned();
            let native_id = module["domain_file_id"].as_str().unwrap().to_owned();
            if repeat {
                assert_eq!(original_ids.get(&path), Some(&native_id));
            } else {
                assert!(original_ids.insert(path, native_id).is_none());
            }
        }
        let analyzed: Vec<_> = rows
            .iter()
            .filter(|v| v["event"] == "program_verified")
            .collect();
        assert_eq!(analyzed.len(), 2);
        let mut phases = std::collections::BTreeSet::new();
        for row in &analyzed {
            let typing = &row["uefi_typing"];
            assert_eq!(typing["complete"], true);
            assert_eq!(
                typing["state"],
                if repeat { "already_typed" } else { "applied" }
            );
            assert_eq!(typing["entry_abi_verified"], true);
            assert_eq!(typing["service_call_abi_verified"], false);
            let e = &typing["evidence"];
            let phase = e["phase"].as_str().unwrap();
            phases.insert(phase);
            match phase {
                "PEI" => {
                    assert_eq!(e["pointer_size"], 4);
                    assert_eq!(e["calling_convention"], "__cdecl");
                }
                "DXE" => {
                    assert_eq!(e["pointer_size"], 8);
                    assert_eq!(e["calling_convention"], "__fastcall");
                }
                _ => panic!("Unexpected fixture phase {phase}"),
            }
            let path = row["path"].as_str().unwrap().to_owned();
            let sha = typing["signature_sha256"].as_str().unwrap().to_owned();
            if repeat {
                assert_eq!(signatures.get(&path), Some(&sha));
            } else {
                assert!(signatures.insert(path, sha).is_none());
            }
        }
        assert_eq!(phases, std::collections::BTreeSet::from(["PEI", "DXE"]));
        assert!(
            analyzed
                .iter()
                .all(|v| v["native_analyzed_flag"] == true && v["analysis_executed"] == !repeat)
        );
        assert_eq!(rows.last().unwrap()["corpus_complete"], false);
        call("start_project_analysis_job", args).await;
        assert_eq!(
            call("job_status", json!({"job_id":job})).await["state"],
            "succeeded"
        );
    }
    call("release_project_session", json!({"project_id":id})).await;
    let _ = client.close_with_timeout(Duration::from_secs(2)).await;
}

/// Existing annotated corpus acceptance. The project must be a disposable
/// restored copy, never the canonical/production project.
#[tokio::test]
#[ignore = "requires a restored disposable firmware project and exact source"]
async fn real_existing_firmware_job() {
    existing_firmware_acceptance(false).await;
}

/// Stronger acceptance: every requested native stage, complete C artifacts,
/// exact firmware binding and an independently verified idempotent resume.
/// Still not proof of arbitrary dynamic calls or complete flash traversal.
#[tokio::test]
#[ignore = "requires an isolated restored corpus, exact source and full job capabilities"]
async fn real_existing_firmware_all_stages_c_export() {
    existing_firmware_acceptance(true).await;
}

async fn existing_firmware_acceptance(full: bool) {
    let url = std::env::var("ANALYZER_G_TEST_MCP_URL").unwrap();
    assert!(matches!(
        reqwest::Url::parse(&url).unwrap().host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    let project = std::env::var("ANALYZER_G_TEST_PROJECT").unwrap();
    assert!(project.starts_with("analyzer_g_acceptance_"));
    let folder = std::env::var("ANALYZER_G_TEST_EXISTING_FOLDER").unwrap();
    let source = std::env::var("ANALYZER_G_TEST_FIRMWARE").unwrap();
    let root = std::path::PathBuf::from(std::env::var("ANALYZER_G_TEST_WORKSPACE").unwrap());
    assert!(
        std::path::Path::new(&source)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    );
    let bytes = std::fs::read(root.join(&source)).unwrap();
    assert!(!bytes.is_empty() && bytes.len() <= 256 * 1024 * 1024);
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let count: usize = std::env::var("ANALYZER_G_TEST_EXISTING_COUNT")
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=512).contains(&count));
    let expected_missing: usize = std::env::var("ANALYZER_G_TEST_EXISTING_MISSING_MAPPING")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    assert!(expected_missing <= count);
    let expected_repairs: usize = if full {
        std::env::var("ANALYZER_G_TEST_EXPECTED_REPAIRS")
            .unwrap()
            .parse()
            .unwrap()
    } else {
        0
    };
    let budget = if full {
        let seconds: u64 = std::env::var("ANALYZER_G_TEST_JOB_BUDGET_SECONDS")
            .unwrap()
            .parse()
            .unwrap();
        assert!((900..=14400).contains(&seconds));
        assert_eq!(
            expected_missing, 0,
            "Full acceptance cannot waive missing executable mappings"
        );
        assert!(expected_repairs <= count);
        Duration::from_secs(seconds)
    } else {
        Duration::from_secs(900)
    };
    let expected_digest = std::env::var("ANALYZER_G_TEST_FIRMWARE_SHA256").unwrap();
    assert_eq!(digest, expected_digest);
    let mut client = ()
        .serve(StreamableHttpClientTransport::with_client(
            reqwest::Client::new(),
            StreamableHttpClientTransportConfig::with_uri(url).reinit_on_expired_session(false),
        ))
        .await
        .unwrap();
    let tools = client.peer().list_all_tools().await.unwrap();
    let job_tool = tools
        .iter()
        .find(|t| t.name == "start_project_analysis_job")
        .unwrap();
    assert_eq!(
        job_tool.input_schema["properties"]["firmware_existing_folder"]["type"],
        "string"
    );
    assert!(!tools.iter().any(|t| matches!(
        t.name.as_ref(),
        "match_firmware_existing" | "bind_firmware_existing_section"
    )));
    if full {
        for field in [
            "repair_compact_pe_mappings",
            "recover_functions",
            "apply_uefi_types",
            "discover_uefi_guids",
            "propagate_uefi_tables",
            "link_guid_candidates",
            "link_service_evidence",
            "export_c",
        ] {
            assert_eq!(
                job_tool.input_schema["properties"][field]["type"], "boolean",
                "Missing full-job capability: {field}"
            );
        }
        assert!(
            tools
                .iter()
                .any(|t| t.name == "verify_project_analysis_job")
        );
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
            serde_json::from_str(&response.content[0].as_text().unwrap().text).unwrap()
        })
    };
    let projects = call("list_projects", json!({"query":project})).await;
    let found: Vec<_> = projects["projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["name"] == project)
        .collect();
    assert_eq!(found.len(), 1);
    let id = found[0]["project_id"].as_str().unwrap();
    call("open_project", json!({"project_id":id})).await;
    assert_eq!(
        call("get_project_info", json!({"project_id":id})).await["program_count"],
        count
    );
    let mut previous_job: Option<String> = None;
    let mut baseline = std::collections::BTreeMap::new();
    for repeat in 0..if full { 2 } else { 1 } {
        let job = Uuid::new_v4().to_string();
        let mut args = json!({"job_id":job,"project_id":id,"firmware_workspace_path":source,
        "firmware_sha256":digest,"firmware_existing_folder":folder,"max_programs":count,"timeout_seconds":240});
        if full {
            for field in [
                "repair_compact_pe_mappings",
                "recover_functions",
                "apply_uefi_types",
                "discover_uefi_guids",
                "propagate_uefi_tables",
                "link_guid_candidates",
                "link_service_evidence",
                "export_c",
            ] {
                args[field] = json!(true);
            }
            if let Some(prior) = &previous_job {
                args["resume_from"] = json!(prior);
            }
        }
        call("start_project_analysis_job", args.clone()).await;
        println!("Existing corpus job: {job}");
        let result = tokio::time::timeout(budget, async {
        let mut last = (0, 0, String::new());
        loop {
            let v = call("job_status", json!({"job_id":job})).await;
            let p = &v["project_progress"];
            let n = p["firmware_bound_existing"].as_u64().unwrap_or(0);
            let verified = p["verified"].as_u64().unwrap_or(0);
            let stage = p["stage"].as_str().unwrap_or("").to_owned();
            let current = (n / 25, verified / 25, stage.clone());
            if current != last || v["terminal"] == true {
                println!(
                    "Existing corpus progress: {stage}; bound={n}; verified={verified}; failed={}",
                    p["failed"]
                );
                last = current;
            }
            if v["terminal"] == true {
                break v;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("Existing corpus job exceeded test budget");
        println!("Existing corpus terminal status: {result}");
        let mut cursor = 0;
        let mut output = String::new();
        loop {
            let v = call(
                "job_read",
                json!({"job_id":job,"cursor":cursor,"max_bytes":65536}),
            )
            .await;
            output.push_str(v["output"].as_str().unwrap());
            let next = v["next_cursor"].as_u64().unwrap();
            assert!(next >= cursor && next <= 2 * 1024 * 1024);
            cursor = next;
            if v["eof"] == true {
                break;
            }
        }
        let rows: Vec<Value> = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let bound: Vec<_> = rows
            .iter()
            .filter(|v| v["event"] == "firmware_section_verified")
            .collect();
        assert_eq!(result["project_progress"]["firmware_bound_existing"], count);
        assert_eq!(bound.len(), count);
        assert!(
            bound
                .iter()
                .all(|v| v["existing_binding"] == true && v["reused"] == true)
        );
        assert_eq!(
            bound
                .iter()
                .map(|v| v["domain_file_id"].as_str().unwrap())
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            count
        );
        assert_eq!(result["native_termination_confirmed"], true, "{result}");
        assert_eq!(result["output_truncated"], false);
        assert_eq!(result["output_discarded"], false);
        assert_eq!(result["output_bytes"].as_u64(), Some(cursor));
        assert_eq!(
            result["output_sha256"],
            Sha256::digest(output.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        assert_eq!(
            call("get_project_info", json!({"project_id":id})).await["program_count"],
            count
        );
        let missing: Vec<_> = rows
            .iter()
            .filter(|v| {
                v["event"] == "program_skipped"
                    && v["reason"] == "no_initialized_executable_mapping"
            })
            .collect();
        for row in &missing {
            println!("Explicit no-executable-mapping diagnostic: {row}");
        }
        for row in rows.iter().filter(|v| {
            matches!(
                v["event"].as_str(),
                Some("program_failed" | "firmware_section_failed")
            )
        }) {
            println!("Confirmed local failure: {row}");
        }
        assert_eq!(missing.len(), expected_missing);
        assert_eq!(
            bound
                .iter()
                .filter(|v| v["native_mapping_verified"] == false)
                .count(),
            expected_missing
        );
        assert_eq!(
            result["project_progress"]["firmware_mapping_unavailable"],
            expected_missing
        );
        assert_eq!(result["project_progress"]["failed"], 0);
        assert_eq!(result["project_progress"]["skipped"], expected_missing);
        assert_eq!(
            result["project_progress"]["verified"],
            count - expected_missing
        );
        assert_eq!(
            result["state"],
            if expected_missing == 0 {
                "succeeded"
            } else {
                "failed"
            },
            "{result}"
        );
        if full {
            let progress = &result["project_progress"];
            assert_eq!(
                progress["firmware_mapping_repaired"],
                if repeat == 0 { expected_repairs } else { 0 }
            );
            assert_eq!(progress["export_complete"], count);
            assert_eq!(progress["export_incomplete"], 0);
            for field in [
                "recovery_incomplete",
                "uefi_typing_incomplete",
                "uefi_table_incomplete",
                "guid_discovery_incomplete",
                "functions_failed",
                "functions_unknown",
                "functions_not_attempted",
            ] {
                assert_eq!(progress[field], 0, "Incomplete {field}: {progress}");
            }
            for field in [
                "guid_candidate_incomplete",
                "dispatch_incomplete",
                "service_evidence_incomplete",
            ] {
                assert_eq!(progress[field], false, "Incomplete {field}: {progress}");
            }
            let proof = call(
                "verify_project_analysis_job",
                json!({"project_id":id,"job_id":job}),
            )
            .await;
            assert_eq!(proof["complete_requested_scope"], true, "{proof}");
            assert_eq!(proof["firmware_source_scope_verified"], true);
            assert_eq!(proof["complete_c_coverage"], true);
            assert_eq!(proof["planned_programs"], count);
            assert_eq!(proof["artifacts_verified"], count);
            assert_eq!(proof["functions_verified"], progress["functions_succeeded"]);
            assert_eq!(
                proof["external_without_local_body"],
                progress["external_without_local_body"]
            );
            assert_eq!(proof["corpus_complete"], false);
            let artifacts: Vec<_> = rows
                .iter()
                .filter(|v| v["event"] == "program_verified")
                .collect();
            assert_eq!(artifacts.len(), count);
            for row in artifacts {
                let path = row["path"].as_str().unwrap().to_owned();
                let export = &row["export"];
                assert_eq!(export["artifact"]["readback_verified"], true);
                let identity = export["identity"].clone();
                let artifact = export["artifact"].clone();
                if repeat == 0 {
                    assert!(baseline.insert(path, (identity, artifact)).is_none());
                } else {
                    assert_eq!(export["reused"], true);
                    assert_eq!(baseline.get(&path), Some(&(identity, artifact)));
                }
            }
            if repeat > 0 {
                assert_eq!(progress["reused"], count);
                assert_eq!(
                    progress["functions_reused"],
                    progress["functions_succeeded"]
                );
            }
            println!("Verified requested native stages and C export: {proof}");
        }
        call("start_project_analysis_job", args).await;
        assert_eq!(
            call("job_status", json!({"job_id":job})).await["output_sha256"],
            result["output_sha256"]
        );
        previous_job = Some(job);
        if full && repeat == 0 {
            call("release_project_session", json!({"project_id":id})).await;
            call("open_project", json!({"project_id":id})).await;
        }
    }
    call("release_project_session", json!({"project_id":id})).await;
    let _ = client.close_with_timeout(Duration::from_secs(2)).await;
}
