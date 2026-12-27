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
    AccountDirectory, HandError, ResolvedAccount, ServiceIdentity, Telemetry, TelemetryConfig,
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
            briareus_git::domain::ForkAcceptance {
                repository: target.destination(),
                id: 7,
                url: None,
                ready: false,
                message: "fixture accepted",
            },
        )?;
        Ok(fixture_fork_result(self.provider, fork))
    }
}

fn fixture_fork_result(provider: Provider, fork: AcceptedFork) -> ForkResult {
    match provider {
        Provider::GitHub => ForkResult::GitHub {
            fork,
            private: false,
        },
        Provider::GitLab => ForkResult::GitLab {
            fork,
            visibility: "private".into(),
            import_status: Some("scheduled".into()),
        },
    }
}

type FixtureClient = rmcp::service::RunningService<rmcp::RoleClient, ()>;

fn fixture_handler(
    provider: Provider,
    resolves: &Arc<AtomicUsize>,
    enabled: &Arc<AtomicBool>,
    calls: &Arc<AtomicUsize>,
) -> SourceControlMcp<Directory, ProviderFixture> {
    let directory = Directory {
        provider,
        resolves: resolves.clone(),
        enabled: enabled.clone(),
    };
    let fixture = ProviderFixture {
        provider,
        calls: calls.clone(),
    };
    let application = SourceControl::new(directory, fixture).unwrap();
    SourceControlMcp::new(application, fixture_telemetry(provider))
}

fn fixture_telemetry(provider: Provider) -> Telemetry {
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "fixture".into(),
        scope: provider.id().into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

async fn connect_fixture(
    provider: Provider,
    handler: SourceControlMcp<Directory, ProviderFixture>,
) -> (FixtureClient, tokio::task::JoinHandle<()>) {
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
    (client, server)
}

async fn call_fixture(
    client: &FixtureClient,
    tool: &str,
    args: &Value,
) -> rmcp::model::CallToolResult {
    client
        .call_tool(
            CallToolRequestParams::new(tool.to_owned())
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap()
}

fn fixture_catalog_source(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => {
            include_str!("../../../services/hands/svc/github/tests/mcp_catalog.json")
        }
        Provider::GitLab => {
            include_str!("../../../services/hands/svc/gitlab/tests/mcp_catalog.json")
        }
    }
}

fn expected_catalog_entry<'a>(baseline: &'a Value, name: &Value) -> &'a Value {
    baseline["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| &tool["name"] == name)
        .unwrap()
}

fn check_catalog_baseline(provider: Provider, tools: &[rmcp::model::Tool]) {
    let source = fixture_catalog_source(provider);
    let baseline: Value = serde_json::from_str(source).unwrap();
    for entry in tools
        .iter()
        .filter(|tool| !matches!(tool.name.as_ref(), "read_project_workflow" | "get_help"))
    {
        let actual = serde_json::to_value(entry).unwrap();
        let expected = expected_catalog_entry(&baseline, &actual["name"]);
        assert_eq!(
            &actual, expected,
            "native wire catalog drift: {}",
            entry.name
        );
    }
}

async fn check_catalog(provider: Provider, client: &FixtureClient) {
    let tools = client.list_all_tools().await.unwrap();
    let count = if provider == Provider::GitHub { 72 } else { 62 };
    assert_eq!(tools.len(), count + 2);
    let help = tools.iter().find(|t| t.name == "get_help").unwrap();
    assert_eq!(json!(help), json!(briareus_guidance::help::tool()));
    check_catalog_baseline(provider, &tools);
    check_fork_schema(&tools);
}

fn check_fork_schema(tools: &[rmcp::model::Tool]) {
    let tool =
        serde_json::to_value(tools.iter().find(|t| t.name == "fork_repository").unwrap()).unwrap();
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
}

fn fork_attempt_args(index: u8, enabled: &AtomicBool) -> Value {
    let mut args =
        json!({"account_id":"fixture","repository":"source/repo","namespace":"team","name":"copy"});
    match index {
        1 => args["extra"] = json!(true),
        2 => args["account_id"] = json!("public"),
        3 => enabled.store(false, Ordering::Relaxed),
        _ => (),
    }
    args
}

async fn check_fork_attempts(client: &FixtureClient, enabled: &AtomicBool) {
    for index in 0..4 {
        let args = fork_attempt_args(index, enabled);
        let result = call_fixture(client, "fork_repository", &args).await;
        assert_eq!(result.is_error.unwrap_or(false), index != 0);
        if index == 0 {
            let value = result.structured_content.unwrap();
            assert_eq!(value["repository"], "team/copy");
            assert_eq!(value["accepted"], true);
            assert_eq!(value["ready"], false);
            assert!(!value.to_string().contains("synthetic-secret"));
        }
    }
}

async fn check_reads(client: &FixtureClient, enabled: &AtomicBool) {
    enabled.store(true, Ordering::Relaxed);
    let args = json!({"account_id":"fixture","repository":"source/repo","ref":"main"});
    let reply = call_fixture(client, "get_commit", &args).await;
    assert_eq!(
        reply.structured_content.unwrap(),
        json!({"account_id":"fixture","repository":"source/repo"})
    );
    enabled.store(false, Ordering::Relaxed);
    let reply = call_fixture(client, "get_commit", &args).await;
    assert!(reply.is_error.unwrap_or(false));
    let bad =
        json!({"account_id":"fixture","repository":"source/repo","ref":"main","unknown":true});
    let reply = call_fixture(client, "get_commit", &bad).await;
    assert!(reply.is_error.unwrap_or(false));
}

async fn check_creates(provider: Provider, client: &FixtureClient, enabled: &AtomicBool) {
    enabled.store(true, Ordering::Relaxed);
    let args = match provider {
        Provider::GitHub => json!({"account_id":"fixture","owner":"team","name":"copy"}),
        Provider::GitLab => json!({"account_id":"fixture","name":"copy"}),
    };
    let result = call_fixture(client, provider.create_tool(), &args).await;
    assert_eq!(
        result.structured_content.unwrap(),
        json!({"created":true,"account_id":"fixture"})
    );
    let mut public = args;
    public["account_id"] = json!("anonymous");
    let result = call_fixture(client, provider.create_tool(), &public).await;
    assert!(result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn shared_runtime_preserves_wire_shape_and_rechecks_selected_account() {
    for provider in [Provider::GitHub, Provider::GitLab] {
        let resolves = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let enabled = Arc::new(AtomicBool::new(true));
        let handler = fixture_handler(provider, &resolves, &enabled, &calls);
        let (client, server) = connect_fixture(provider, handler).await;
        check_catalog(provider, &client).await;
        check_fork_attempts(&client, &enabled).await;
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(resolves.load(Ordering::Relaxed), 2);
        check_reads(&client, &enabled).await;
        assert_eq!(resolves.load(Ordering::Relaxed), 4);
        check_creates(provider, &client, &enabled).await;
        assert_eq!(resolves.load(Ordering::Relaxed), 5);
        client.cancel().await.unwrap();
        server.abort();
    }
}

fn configure_identity(
    policy: &mut briareus_git::policy::RuntimePolicy,
    name: &str,
    email: &str,
    account: &str,
) {
    policy.commit_identity.name = name.into();
    policy.commit_identity.email = email.into();
    policy.commit_identity.account_id = Some(account.into());
}

fn set_configured_fixture(policy: &mut briareus_git::policy::RuntimePolicy) {
    configure_identity(
        policy,
        "Configured Agent",
        "configured@example.test",
        "fixture",
    );
}

fn identity_policy(
    mode: usize,
    account_id: Option<&str>,
) -> Result<briareus_git::policy::RuntimePolicy, HandError> {
    let mut policy = briareus_git::policy::RuntimePolicy::default();
    match mode {
        0 => (),
        1 if account_id == Some("fixture") => {
            set_configured_fixture(&mut policy);
        }
        1 => return Err(HandError::AccountUnavailable),
        2 => return Err(HandError::Invalid("invalid commit identity".into())),
        3 => return Err(HandError::Runtime("owner policy unavailable")),
        4 => policy.commit_identity.account_id = Some("fixture".into()),
        5 => configure_identity(&mut policy, "Wrong account", "other@example.test", "other"),
        _ => return Err(HandError::Invalid("unbound legacy identity".into())),
    }
    Ok(policy)
}

async fn check_identity_modes(client: &FixtureClient, args: &Value, state: &AtomicUsize) {
    for mode in [0, 1, 2, 3, 4, 5, 6] {
        state.store(mode, Ordering::SeqCst);
        let reply = call_fixture(client, "authorize_local_git", args).await;
        assert_eq!(
            reply.is_error.unwrap_or(false),
            matches!(mode, 2 | 3 | 5 | 6)
        );
        if !matches!(mode, 2 | 3 | 5 | 6) {
            let value = reply.structured_content.unwrap();
            assert_eq!(value["account_id"], "fixture");
            let expected = if mode == 1 {
                json!({"name":"Configured Agent","email":"configured@example.test"})
            } else {
                json!({"name":"Provider Fixture","email":"provider@example.test"})
            };
            assert_eq!(value["git_identity"], expected);
        }
    }
}

async fn check_blocked_identity(client: &FixtureClient, args: &Value, enabled: &AtomicBool) {
    let mut bad = args.clone();
    bad["commit_identity"] = json!({"name":"Injected","email":"wrong@example.test"});
    let response = call_fixture(client, "authorize_local_git", &bad).await;
    assert!(response.is_error.unwrap_or(false));
    enabled.store(false, Ordering::Relaxed);
    let response = call_fixture(client, "authorize_local_git", args).await;
    assert!(response.is_error.unwrap_or(false));
}

async fn check_identity_provider(provider: Provider, state: Arc<AtomicUsize>) {
    let current = state.clone();
    let policy = briareus_git::policy::PolicyClient::fixture(move |_, account| {
        identity_policy(current.load(Ordering::SeqCst), account)
    });
    let enabled = Arc::new(AtomicBool::new(true));
    let resolves = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let handler = fixture_handler(provider, &resolves, &enabled, &calls).with_policy(policy);
    let (client, task) = connect_fixture(provider, handler).await;
    let args =
        json!({"account_id":"fixture","repository":"source/repo","destination":"projects/repo"});
    check_identity_modes(&client, &args, &state).await;
    assert_eq!(resolves.load(Ordering::Relaxed), 4);
    state.store(1, Ordering::SeqCst);
    check_blocked_identity(&client, &args, &enabled).await;
    client.cancel().await.unwrap();
    task.abort();
}

#[tokio::test]
async fn commit_identity_comes_from_owner_policy_not_tool_arguments() {
    let state = Arc::new(AtomicUsize::new(0));
    for provider in [Provider::GitHub, Provider::GitLab] {
        check_identity_provider(provider, state.clone()).await;
    }
}
