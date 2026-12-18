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
        if self == Self::AnalyzerG {
            let parsed = reqwest::Url::parse(&url).unwrap();
            assert!(matches!(
                parsed.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]")
            ));
        }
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
