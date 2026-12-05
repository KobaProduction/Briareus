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
