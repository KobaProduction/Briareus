//! Opt-in acceptance against an isolated, pre-created native Ghidra test project.
//! Do not point this test at production or an analyst's project.
use std::time::Duration;

use rmcp::{
    ServiceExt,
    model::{CallToolRequestParams, CallToolResult, Tool},
    service::{RoleClient, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "java_acceptance/bulk.rs"]
mod bulk;
#[path = "java_acceptance/contract.rs"]
mod contract;
#[path = "java_acceptance/workspace.rs"]
mod workspace;

type Session = RunningService<RoleClient, ()>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum JavaEndpoint {
    AnalyzerG,
    NativeGhidra,
}

impl JavaEndpoint {
    fn url(self) -> String {
        let variable = match self {
            Self::AnalyzerG => "ANALYZER_G_TEST_MCP_URL",
            Self::NativeGhidra => "GHIDRA_TEST_MCP_URL",
        };
        let url = std::env::var(variable).expect("Java test MCP endpoint is required");
        let parsed = reqwest::Url::parse(&url).unwrap();
        assert!(matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]")
        ));
        url
    }
}

struct JavaMcpClient {
    session: Session,
}

impl JavaMcpClient {
    async fn connect(endpoint: JavaEndpoint) -> Self {
        let transport = StreamableHttpClientTransport::with_client(
            reqwest::Client::new(),
            StreamableHttpClientTransportConfig::with_uri(endpoint.url())
                .reinit_on_expired_session(false),
        );
        Self {
            session: ().serve(transport).await.unwrap(),
        }
    }

    async fn invoke(&self, name: &'static str, args: Value) -> CallToolResult {
        let request =
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
        self.session.peer().call_tool(request).await.unwrap()
    }

    async fn call(&self, name: &'static str, args: Value) -> Value {
        let result = self.invoke(name, args).await;
        assert_ne!(result.is_error, Some(true), "{name}: {:?}", result.content);
        result.structured_content.unwrap_or_else(|| {
            let text = result.content[0]
                .as_text()
                .expect("text result")
                .text
                .clone();
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        })
    }

    async fn expect_error(&self, name: &'static str, args: Value) {
        let result = self.invoke(name, args).await;
        assert_eq!(result.is_error, Some(true), "{name}: {:?}", result.content);
    }

    async fn close(mut self) {
        let _ = self
            .session
            .close_with_timeout(Duration::from_secs(2))
            .await;
    }
}

#[tokio::test]
#[ignore = "requires an isolated local Analyzer-G, Ghidra Hand and Java worker with project storage"]
async fn real_java_project_rename() {
    let client = JavaMcpClient::connect(JavaEndpoint::AnalyzerG).await;
    let name = format!("test-rename-{}", Uuid::new_v4());
    let new_name = format!("{name}-new");
    let created = client
        .call(
            "project_create",
            json!({"operation":"create_project","name":name}),
        )
        .await;
    let id = created["project_id"].as_str().unwrap();
    let next = rename_after_close(&client, id, &new_name).await;
    verify_renamed_project(&client, &next, &new_name).await;
    client.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated local Analyzer-G, Ghidra Hand and Java worker with project storage"]
async fn real_java_program_selection_errors_preserve_session() {
    let client = JavaMcpClient::connect(JavaEndpoint::AnalyzerG).await;
    let name = format!("test-selection-{}", Uuid::new_v4());
    let created = client
        .call(
            "project_create",
            json!({"operation":"create_project","name":name}),
        )
        .await;
    let id = created["project_id"].as_str().unwrap();
    let session = json!({"operation":"project_session_info","project_id":id});
    let before = client.call("project_read", session.clone()).await;
    let errors = selection_failures(&client, id).await;
    let after = client.call("project_read", session).await;
    remove_selection_fixture(client, id).await;
    assert_eq!(before["session"], "active");
    assert!(before["session_generation"].is_string());
    assert_eq!(after["session_generation"], before["session_generation"]);
    assert_selection_errors(errors);
}

async fn remove_selection_fixture(client: JavaMcpClient, id: &str) {
    client
        .call(
            "project_delete",
            json!({"operation":"delete_project","project_id":id}),
        )
        .await;
    client.close().await;
}

async fn selection_failures(client: &JavaMcpClient, id: &str) -> (CallToolResult, CallToolResult) {
    let missing = client
        .invoke(
            "program_session",
            json!({
                "operation":"open_project_program","project_id":id,
                "path":"/missing.elf","auto_analyze":false
            }),
        )
        .await;
    let closed = client
        .invoke(
            "program_session",
            json!({
                "operation":"switch_program","project_id":id,"program":"/missing.elf"
            }),
        )
        .await;
    (missing, closed)
}

fn assert_selection_errors((missing, closed): (CallToolResult, CallToolResult)) {
    for (response, category) in [(missing, "program_not_found"), (closed, "program_not_open")] {
        assert_eq!(response.is_error, Some(true));
        assert_eq!(
            response.structured_content.unwrap()["failure_category"],
            category
        );
        let hint = response.content.iter().any(|block| {
            block
                .as_text()
                .is_some_and(|text| text.text.contains("auto_analyze=false"))
        });
        assert_eq!(hint, category == "program_not_open");
    }
}

async fn rename_after_close(client: &JavaMcpClient, id: &str, new_name: &str) -> String {
    let request = json!({"operation":"rename_project","project_id":id,"new_name":new_name});
    client.expect_error("project_rename", request.clone()).await;
    client
        .call(
            "project_session",
            json!({"operation":"close_project","project_id":id}),
        )
        .await;
    client
        .expect_error(
            "project_rename",
            json!({"operation":"rename_project","project_id":id,"new_name":"../invalid"}),
        )
        .await;
    check_rename_result(client, request, id, new_name).await
}

async fn check_rename_result(
    client: &JavaMcpClient,
    request: Value,
    id: &str,
    new_name: &str,
) -> String {
    let renamed = client.call("project_rename", request).await;
    assert_eq!(renamed["previous_project_id"], id);
    assert_eq!(renamed["name"], new_name);
    let next = renamed["project_id"].as_str().unwrap();
    assert_ne!(next, id);
    let stale = client
        .invoke(
            "project_session",
            json!({"operation":"open_project","project_id":id}),
        )
        .await;
    assert_eq!(stale.is_error, Some(true));
    assert_eq!(
        stale.structured_content.unwrap()["failure_category"],
        "project_not_found"
    );
    next.to_owned()
}

async fn verify_renamed_project(client: &JavaMcpClient, next: &str, new_name: &str) {
    client
        .call(
            "project_session",
            json!({"operation":"open_project","project_id":next}),
        )
        .await;
    let info = client
        .call(
            "project_read",
            json!({"operation":"get_project_info","project_id":next}),
        )
        .await;
    assert_eq!(info["project_name"], new_name);
    let delete = json!({"operation":"delete_project","project_id":next});
    client.call("project_delete", delete).await;
}

struct JavaFixture {
    client: JavaMcpClient,
    tools: Vec<Tool>,
    project_name: String,
    program_name: String,
    project_id: String,
}

#[tokio::test]
#[ignore = "requires an explicitly provisioned disposable Java worker and Rust Analyzer-G"]
async fn real_java_project_roundtrip() {
    let fixture = JavaFixture::prepare().await;
    fixture.verify_program_selection().await;
    let entry = fixture.verify_semantic_analysis().await;
    fixture.verify_managed_jobs(&entry).await;
    fixture.verify_annotations(&entry).await;
    fixture.verify_workspace(&entry).await;
    fixture.verify_evidence(&entry).await;
    fixture.finish().await;
}
