//! Native HTTP/MCP contract without production provider credentials.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use briareus_git::{
    application::{ForkProvider, SourceControl},
    domain::{AcceptedFork, ForkResult, ForkTarget, Provider},
    mcp::SourceControlMcp,
};
use briareus_hand_core::{
    AccountDirectory, AuditReporter, AuditReporterConfig, HandError, ResolvedAccount,
    ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use rmcp::{
    ServiceExt,
    model::CallToolRequestParams,
    transport::streamable_http_client::{
        StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};

struct Directory {
    provider: Provider,
    resolves: Arc<AtomicUsize>,
    enabled: Arc<AtomicBool>,
}

impl AccountDirectory for Directory {
    fn provider(&self) -> &str {
        self.provider.id()
    }
    async fn sources(&self) -> Result<Value, HandError> {
        Ok(json!({"sources":[],"count":0}))
    }
    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        self.resolves.fetch_add(1, Ordering::Relaxed);
        if selector != "fixture" {
            return Err(HandError::AccountUnavailable);
        }
        serde_json::from_value(
            json!({"id":"fixture","alias":"fixture","provider":self.provider.id(),
            "auth_type":"fixture","base_url":"https://example.test","credential":"synthetic-secret",
            "enabled":self.enabled.load(Ordering::Relaxed),"verify_tls":true}),
        )
        .map_err(|_| HandError::InvalidResponse)
    }
}

struct ProviderFixture {
    provider: Provider,
    calls: Arc<AtomicUsize>,
}

impl ForkProvider for ProviderFixture {
    fn provider(&self) -> Provider {
        self.provider
    }
    async fn fork(
        &self,
        account: ResolvedAccount,
        target: ForkTarget,
    ) -> Result<ForkResult, HandError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let fork = AcceptedFork::new(
            &target,
            &account.id,
            target.destination(),
            7,
            None,
            false,
            "fixture accepted",
        )?;
        Ok(match self.provider {
            Provider::GitHub => ForkResult::GitHub {
                fork,
                private: false,
            },
            Provider::GitLab => ForkResult::GitLab {
                fork,
                visibility: "private".into(),
                import_status: Some("scheduled".into()),
            },
        })
    }
}

#[tokio::test]
async fn shared_runtime_preserves_wire_shape_and_rechecks_selected_account() {
    for provider in [Provider::GitHub, Provider::GitLab] {
        let resolves = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let enabled = Arc::new(AtomicBool::new(true));
        let application = SourceControl::new(
            Directory {
                provider,
                resolves: resolves.clone(),
                enabled: enabled.clone(),
            },
            ProviderFixture {
                provider,
                calls: calls.clone(),
            },
        )
        .unwrap();
        let audit = AuditReporter::start("", "", AuditReporterConfig::default()).unwrap();
        let telemetry = Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "fixture".into(),
            scope: provider.id().into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap();
        let handler = SourceControlMcp::new(application, audit, telemetry);
        let identity = ServiceIdentity::new(provider.id(), provider.id(), "svc").unwrap();
        let router = private_mcp_router(
            handler,
            identity,
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(uri).reinit_on_expired_session(false),
        );
        let client = ().serve(transport).await.unwrap();
        let tools = client.list_all_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        let tool = serde_json::to_value(&tools[0]).unwrap();
        let baseline = match provider {
            Provider::GitHub => {
                include_str!("../../../services/hands/svc/github/tests/mcp_catalog.json")
            }
            Provider::GitLab => {
                include_str!("../../../services/hands/svc/gitlab/tests/mcp_catalog.json")
            }
        };
        let baseline: Value = serde_json::from_str(baseline).unwrap();
        let expected = baseline["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "fork_repository")
            .unwrap();
        assert_eq!(&tool, expected, "native wire catalog drift");

        assert_eq!(tool["name"], "fork_repository");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(
            tool["inputSchema"]["required"],
            json!(["account_id", "repository", "namespace", "name"])
        );
        assert_eq!(
            tool["annotations"],
            json!({"readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":true})
        );
        let args = json!({"account_id":"fixture","repository":"source/repo","namespace":"team","name":"copy"});
        for index in 0..4 {
            let mut args = args.clone();
            if index == 1 {
                args["extra"] = json!(true);
            }
            if index == 2 {
                args["account_id"] = json!("public");
            }
            if index == 3 {
                enabled.store(false, Ordering::Relaxed);
            }
            let response = client
                .call_tool(
                    CallToolRequestParams::new("fork_repository")
                        .with_arguments(args.as_object().unwrap().clone()),
                )
                .await
                .unwrap();
            let result = response;
            assert_eq!(result.is_error.unwrap_or(false), index != 0);
            if index == 0 {
                let value = result.structured_content.unwrap();
                assert_eq!(value["repository"], "team/copy");
                assert_eq!(value["accepted"], true);
                assert_eq!(value["ready"], false);
                assert!(!value.to_string().contains("synthetic-secret"));
            }
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(resolves.load(Ordering::Relaxed), 2);
        client.cancel().await.unwrap();
        server.abort();
    }
}
