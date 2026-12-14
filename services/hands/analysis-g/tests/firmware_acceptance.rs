//! Explicit opt-in; use only fresh loopback workers and a disposable project.
use std::time::Duration;

use rmcp::{
    ServiceExt,
    model::{CallToolRequestParams, CallToolResult},
    service::{RoleClient, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[path = "firmware_acceptance/existing_corpus.rs"]
mod existing_corpus;
#[path = "firmware_acceptance/synthetic.rs"]
mod synthetic;

type Session = RunningService<RoleClient, ()>;

struct FirmwareMcpClient {
    session: Session,
}

impl FirmwareMcpClient {
    async fn connect() -> Self {
        let url = std::env::var("ANALYZER_G_TEST_MCP_URL").unwrap();
        assert!(matches!(
            reqwest::Url::parse(&url).unwrap().host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]")
        ));
        let transport = StreamableHttpClientTransport::with_client(
            reqwest::Client::new(),
            StreamableHttpClientTransportConfig::with_uri(url).reinit_on_expired_session(false),
        );
        Self {
            session: ().serve(transport).await.unwrap(),
        }
    }

    async fn call(&self, name: &'static str, args: Value) -> Value {
        let request =
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
        let reply = self.session.peer().call_tool(request).await.unwrap();
        assert_ne!(reply.is_error, Some(true), "{name}: {:?}", reply.content);
        decode_mcp_result(reply)
    }

    async fn close(mut self) {
        let _ = self
            .session
            .close_with_timeout(Duration::from_secs(2))
            .await;
    }
}

fn decode_mcp_result(reply: CallToolResult) -> Value {
    reply
        .structured_content
        .unwrap_or_else(|| serde_json::from_str(&reply.content[0].as_text().unwrap().text).unwrap())
}

fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes.as_ref())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[tokio::test]
#[ignore = "requires isolated Java firmware-utils, Ghidra Hand and Analyzer-G"]
async fn real_firmware_job() {
    synthetic::accept_synthetic_firmware().await;
}

/// Existing annotated corpus acceptance. The project must be a disposable
/// restored copy, never the canonical/production project.
#[tokio::test]
#[ignore = "requires a restored disposable firmware project and exact source"]
async fn real_existing_firmware_job() {
    existing_corpus::accept_existing_corpus(existing_corpus::CorpusAcceptance::ExistingBindings)
        .await;
}

/// Stronger acceptance: every requested native stage, complete C artifacts,
/// exact firmware binding and an independently verified idempotent resume.
/// Still not proof of arbitrary dynamic calls or complete flash traversal.
#[tokio::test]
#[ignore = "requires an isolated restored corpus, exact source and full job capabilities"]
async fn real_existing_firmware_all_stages_c_export() {
    existing_corpus::accept_existing_corpus(
        existing_corpus::CorpusAcceptance::CompleteNativeAnalysis,
    )
    .await;
}
