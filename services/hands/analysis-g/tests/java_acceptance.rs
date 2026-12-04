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
    assert!(
        !tools
            .iter()
            .any(|t| t.name == "list_scripts" || t.name == "run_analysis_script_inline")
    );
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
    let functions = call("list_actions", json!({"project_id":id,"program":program})).await;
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
    call("close_project", json!({"project_id":id})).await;
    let _ = client.close_with_timeout(Duration::from_secs(2)).await;
    println!("Real Java project, behavior, IR, dry-run, save and reopen checks passed");
}
