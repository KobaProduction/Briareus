//! Native HTTP/MCP contract without production provider credentials.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use briareus_git::{
    application::{SourceControl, SourceControlProvider},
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

impl SourceControlProvider for ProviderFixture {
    fn workflow_skill(&self) -> &'static str {
        "# Isolated test workflow"
    }
    fn source_fingerprint(&self) -> &'static str {
        "src-000000000000"
    }

    fn provider(&self) -> Provider {
        self.provider
    }
    fn read_tools(&self) -> &'static [&'static str] {
        match self.provider {
            Provider::GitHub => briareus_git::read::GITHUB_READS,
            Provider::GitLab => briareus_git::read::GITLAB_READS,
        }
    }

    async fn read<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::read::ReadOperation,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn collaborate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::collaboration::Collaboration,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn ci<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::ci::CiOperation,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn review<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::review::ReviewOperation,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn account<D: AccountDirectory>(
        &self,
        directory: &D,
        _operation: briareus_git::accounts::AccountOperation,
    ) -> Result<Value, HandError> {
        directory.sources().await
    }
    async fn mutate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::mutation::MutationOperation,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn local_git<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::local_git::LocalOperation,
        identity: &briareus_git::policy::CommitIdentity,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        identity.require_account(&account.id)?;
        let (name, email) = identity
            .configured()
            .unwrap_or(("Provider Fixture", "provider@example.test"));
        Ok(json!({"account_id":account.id,"git_identity":{"name":name,"email":email}}))
    }
    async fn create(
        &self,
        account: ResolvedAccount,
        _operation: briareus_git::provision::CreateOperation,
    ) -> Result<Value, HandError> {
        Ok(json!({"created":true,"account_id":account.id}))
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
        let count = if provider == Provider::GitHub { 72 } else { 62 };
        assert_eq!(tools.len(), count + 1);
        let baseline = match provider {
            Provider::GitHub => {
                include_str!("../../../services/hands/svc/github/tests/mcp_catalog.json")
            }
            Provider::GitLab => {
                include_str!("../../../services/hands/svc/gitlab/tests/mcp_catalog.json")
            }
        };
        let baseline: Value = serde_json::from_str(baseline).unwrap();
        for entry in tools
            .iter()
            .filter(|tool| tool.name != "read_project_workflow")
        {
            let actual = serde_json::to_value(entry).unwrap();
            let expected = baseline["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == actual["name"])
                .unwrap();
            assert_eq!(
                &actual, expected,
                "native wire catalog drift: {}",
                entry.name
            );
        }
        let tool =
            serde_json::to_value(tools.iter().find(|t| t.name == "fork_repository").unwrap())
                .unwrap();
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
        enabled.store(true, Ordering::Relaxed);
        let args = json!({"account_id":"fixture","repository":"source/repo","ref":"main"});
        let reply = client
            .call_tool(
                CallToolRequestParams::new("get_commit")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(
            reply.structured_content.unwrap(),
            json!({"account_id":"fixture","repository":"source/repo"})
        );
        enabled.store(false, Ordering::Relaxed);
        let reply = client
            .call_tool(
                CallToolRequestParams::new("get_commit")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert!(reply.is_error.unwrap_or(false));
        let bad =
            json!({"account_id":"fixture","repository":"source/repo","ref":"main","unknown":true});
        let reply = client
            .call_tool(
                CallToolRequestParams::new("get_commit")
                    .with_arguments(bad.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert!(reply.is_error.unwrap_or(false));
        assert_eq!(resolves.load(Ordering::Relaxed), 4);

        enabled.store(true, Ordering::Relaxed);
        let args = match provider {
            Provider::GitHub => json!({"account_id":"fixture","owner":"team","name":"copy"}),
            Provider::GitLab => json!({"account_id":"fixture","name":"copy"}),
        };
        let result = client
            .call_tool(
                CallToolRequestParams::new(provider.create_tool())
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(
            result.structured_content.unwrap(),
            json!({"created":true,"account_id":"fixture"})
        );
        let mut public = args;
        public["account_id"] = json!("anonymous");
        let result = client
            .call_tool(
                CallToolRequestParams::new(provider.create_tool())
                    .with_arguments(public.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert!(result.is_error.unwrap_or(false));
        assert_eq!(resolves.load(Ordering::Relaxed), 5);
        client.cancel().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn commit_identity_policy_is_read_from_panel_not_tool_arguments() {
    use axum::{
        Json, Router,
        extract::{Query, State},
        http::{HeaderMap, StatusCode},
        routing::get,
    };
    use briareus_git::policy::PolicyClient;
    let state = Arc::new(AtomicUsize::new(0));
    let policy = Router::new().route("/internal/runtime-settings/{provider}", get(|State(mode): State<Arc<AtomicUsize>>, Query(q): Query<std::collections::BTreeMap<String,String>>, headers: HeaderMap| async move {
        assert_eq!(headers["authorization"], "Bearer fixture-panel");
        assert_eq!(q.get("include_commit_identity").map(String::as_str), Some("true"));
        let mut value = json!({"local_first_guidance":true,"local_git_transport_enabled":true,"remote_source_mutations_enabled":false});
        let status = match mode.load(Ordering::SeqCst) {
            0 => StatusCode::OK, // previous API / automatic mode
            1 => { assert_eq!(q.get("account_id").map(String::as_str), Some("fixture")); value["commit_identity"] = json!({"name":"Configured Agent","email":"configured@example.test","account_id":"fixture"}); StatusCode::OK },
            2 => { value["commit_identity"] = json!({"name":"Invalid","email":""}); StatusCode::OK },
            3 => StatusCode::SERVICE_UNAVAILABLE,
            4 => { value["commit_identity"] = json!({"name":"","email":"","account_id":"fixture"}); StatusCode::OK },
            5 => { value["commit_identity"] = json!({"name":"Wrong account","email":"other@example.test","account_id":"other"}); StatusCode::OK },
            _ => { value["commit_identity"] = json!({"name":"Old global","email":"legacy@example.test"}); StatusCode::OK }
        };
        (status,Json(value))
    })).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let policy_task = tokio::spawn(async move { axum::serve(listener, policy).await.unwrap() });
    for provider in [Provider::GitHub, Provider::GitLab] {
        let enabled = Arc::new(AtomicBool::new(true));
        let resolves = Arc::new(AtomicUsize::new(0));
        let application = SourceControl::new(
            Directory {
                provider,
                resolves: resolves.clone(),
                enabled: enabled.clone(),
            },
            ProviderFixture {
                provider,
                calls: Arc::new(AtomicUsize::new(0)),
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
        let handler = SourceControlMcp::new(application, audit, telemetry)
            .with_policy(PolicyClient::new(&origin, "fixture-panel").unwrap());
        let router = private_mcp_router(
            handler,
            ServiceIdentity::new(provider.id(), provider.id(), "svc").unwrap(),
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = ()
            .serve(StreamableHttpClientTransport::from_config(
                StreamableHttpClientTransportConfig::with_uri(uri).reinit_on_expired_session(false),
            ))
            .await
            .unwrap();
        let args = json!({"account_id":"fixture","repository":"source/repo","destination":"projects/repo"});
        for mode in [0, 1, 2, 3, 4, 5, 6] {
            state.store(mode, Ordering::SeqCst);
            let response = client
                .call_tool(
                    CallToolRequestParams::new("authorize_local_git")
                        .with_arguments(args.as_object().unwrap().clone()),
                )
                .await
                .unwrap();
            assert_eq!(
                response.is_error.unwrap_or(false),
                matches!(mode, 2 | 3 | 5 | 6)
            );
            if !matches!(mode, 2 | 3 | 5 | 6) {
                let value = response.structured_content.unwrap();
                assert_eq!(value["account_id"], "fixture");
                assert_eq!(
                    value["git_identity"],
                    if mode == 1 {
                        json!({"name":"Configured Agent","email":"configured@example.test"})
                    } else {
                        json!({"name":"Provider Fixture","email":"provider@example.test"})
                    }
                );
            }
        }
        assert_eq!(resolves.load(Ordering::Relaxed), 4);
        state.store(1, Ordering::SeqCst);
        let mut bad = args.clone();
        bad["commit_identity"] = json!({"name":"Injected","email":"wrong@example.test"});
        let response = client
            .call_tool(
                CallToolRequestParams::new("authorize_local_git")
                    .with_arguments(bad.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert!(response.is_error.unwrap_or(false));
        enabled.store(false, Ordering::Relaxed);
        let response = client
            .call_tool(
                CallToolRequestParams::new("authorize_local_git")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert!(response.is_error.unwrap_or(false));
        client.cancel().await.unwrap();
        task.abort();
    }
    policy_task.abort();
}
