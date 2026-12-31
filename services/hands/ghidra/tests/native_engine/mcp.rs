use super::*;

fn mcp_fixture_telemetry() -> briareus_hand_core::Telemetry {
    use briareus_hand_core::{Telemetry, TelemetryConfig};
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-ghidra-test".into(),
        scope: "ghidra".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

async fn mcp_fixture_handler(engine: Engine) -> briareus_ghidra::mcp::Ghidra {
    use briareus_ghidra::{
        catalog::{Catalog, CatalogRuntime, LiveCatalog},
        mcp::Ghidra,
    };
    let catalog = Catalog::from_schema(engine.schema().await.unwrap()).unwrap();
    let pool = ProjectPool::connect(vec![engine]).await.unwrap();
    Ghidra {
        catalog: LiveCatalog::new(catalog, CatalogRuntime::default()),
        projects: pool,
        transfers: None,
        supervisor: None,
        session_settings: None,
        jobs: None,
        telemetry: mcp_fixture_telemetry(),
        user_guidance: None,
    }
}

fn mcp_fixture_router(handler: briareus_ghidra::mcp::Ghidra) -> Router {
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    let identity =
        briareus_hand_core::ServiceIdentity::new("ghidra", "Ghidra", "analysis").unwrap();
    private_mcp_router(
        handler,
        identity,
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
}

fn mcp_call(name: &'static str, args: Value) -> rmcp::model::CallToolRequestParams {
    rmcp::model::CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone())
}

async fn assert_initial_mcp_catalog(peer: &rmcp::service::Peer<rmcp::service::RoleClient>) {
    let tools = peer.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 8);
    assert!(tools.iter().any(|tool| tool.name == "get_help"));
    assert!(tools.iter().any(|tool| tool.name == "list_functions"));
    assert!(!tools.iter().any(|tool| tool.name == "list_actions"));
}

async fn assert_live_mcp_revision(
    peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
    fixture: &Fixture,
    revision: usize,
    present: bool,
) {
    fixture.schema_revision.store(revision, Ordering::SeqCst);
    let tools = peer.list_all_tools().await.unwrap();
    assert_eq!(
        tools.iter().any(|tool| tool.name == "get_fixture_relation"),
        present
    );
}

async fn assert_live_mcp_schema_refresh(
    peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
    fixture: &Fixture,
) {
    assert_initial_mcp_catalog(peer).await;
    assert_live_mcp_revision(peer, fixture, 1, true).await;
    assert_live_mcp_revision(peer, fixture, 0, false).await;
    assert_eq!(fixture.called.load(Ordering::SeqCst), 0);
}

async fn assert_mcp_project_admission(
    peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
) -> String {
    let listed = peer
        .call_tool(mcp_call("list_projects", json!({})))
        .await
        .unwrap();
    assert_eq!(listed.structured_content.unwrap()["count"], 2);
    let project = id("alpha");
    let opened = peer
        .call_tool(mcp_call("open_project", json!({"project_id":project})))
        .await
        .unwrap();
    assert_eq!(opened.structured_content.unwrap()["session"], "active");
    project
}

async fn assert_mcp_native_tool_scope(
    peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
    fixture: &Fixture,
    project: &str,
) {
    let missing = peer
        .call_tool(mcp_call("list_functions", json!({"project_id":project})))
        .await
        .unwrap();
    assert_eq!(missing.is_error, Some(true));
    assert_eq!(fixture.called.load(Ordering::SeqCst), 0);
    let selected = peer
        .call_tool(mcp_call(
            "list_functions",
            json!({"project_id":project,"program":"alpha.bin"}),
        ))
        .await
        .unwrap();
    let data = selected.structured_content.unwrap();
    assert_eq!(data["project"], "alpha");
    assert_eq!(data["functions"], json!([]));
}

async fn assert_mcp_rejected_unreviewed_tool_and_close(
    peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
    fixture: &Fixture,
    project: &str,
) {
    let rejected = peer
        .call_tool(mcp_call(
            "list_actions",
            json!({"project_id":project,"program":"alpha.bin"}),
        ))
        .await
        .unwrap();
    assert_eq!(rejected.is_error, Some(true));
    assert_eq!(fixture.called.load(Ordering::SeqCst), 1);
    let closed = peer
        .call_tool(mcp_call("close_project", json!({"project_id":project})))
        .await
        .unwrap();
    assert_eq!(closed.structured_content.unwrap()["closed"], true);
}

async fn assert_mcp_contract_roundtrip(
    peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
    fixture: &Fixture,
) {
    assert_live_mcp_schema_refresh(peer, fixture).await;
    let project = assert_mcp_project_admission(peer).await;
    assert_mcp_native_tool_scope(peer, fixture, &project).await;
    assert_mcp_rejected_unreviewed_tool_and_close(peer, fixture, &project).await;
}

async fn serve_mcp_fixture(app: Router) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (uri, server)
}

#[tokio::test]
async fn native_mcp_roundtrip_preserves_project_and_tool_contract() {
    let (a, engine, worker_task) = fixture().await;
    let app = mcp_fixture_router(mcp_fixture_handler(engine).await);
    let (uri, server) = serve_mcp_fixture(app).await;
    let transport = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(uri).reinit_on_expired_session(false),
    );
    let mut client = ().serve(transport).await.unwrap();
    assert_mcp_contract_roundtrip(client.peer(), &a).await;
    let _ = client.close_with_timeout(Duration::from_secs(2)).await;
    server.abort();
    worker_task.abort();
}

#[test]
fn same_public_shape_does_not_hide_native_source_difference() {
    use briareus_ghidra::catalog::Catalog;
    let native = json!({"path":"/load_program_from_project","method":"POST",
        "params":[{"name":"path","type":"string","source":"body","required":true}]});
    let a =
        Catalog::from_schema(serde_json::from_value(json!({"tools":[native.clone()]})).unwrap())
            .unwrap();
    let mut altered = native;
    altered["params"][0]["source"] = json!("query");
    let b =
        Catalog::from_schema(serde_json::from_value(json!({"tools":[altered]})).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(a.tools()).unwrap(),
        serde_json::to_value(b.tools()).unwrap()
    );
    assert!(!a.same_contract(&b));
    assert!(a.same_contract(&a.clone()));
}

async fn assert_catalog_version_rejected(
    pool: &ProjectPool,
    catalog: &briareus_ghidra::catalog::LiveCatalog,
    route_present: bool,
) {
    assert!(catalog.refresh(pool).await.is_err());
    assert_eq!(
        catalog
            .snapshot()
            .await
            .get("get_fixture_relation")
            .is_some(),
        route_present
    );
}

async fn assert_catalog_version_accepted(
    pool: &ProjectPool,
    catalog: &briareus_ghidra::catalog::LiveCatalog,
    route_present: bool,
) {
    assert_eq!(
        catalog
            .refresh(pool)
            .await
            .unwrap()
            .get("get_fixture_relation")
            .is_some(),
        route_present
    );
}

async fn exercise_catalog_revision_consensus(
    pool: &ProjectPool,
    catalog: &briareus_ghidra::catalog::LiveCatalog,
    a: &Fixture,
    b: &Fixture,
) {
    a.schema_revision.store(1, Ordering::SeqCst);
    assert_catalog_version_rejected(pool, catalog, false).await;
    b.schema_revision.store(1, Ordering::SeqCst);
    assert_catalog_version_accepted(pool, catalog, true).await;
    a.schema_revision.store(0, Ordering::SeqCst);
    assert_catalog_version_rejected(pool, catalog, true).await;
    b.schema_revision.store(0, Ordering::SeqCst);
    assert_catalog_version_accepted(pool, catalog, false).await;
}

#[tokio::test]
async fn live_catalog_requires_common_worker_schema() {
    use briareus_ghidra::catalog::{CatalogRuntime, LiveCatalog};
    let (a, engine_a, task_a) = fixture().await;
    let (b, engine_b, task_b) = fixture().await;
    let runtime = CatalogRuntime::default();
    let initial = runtime.build(engine_a.schema().await.unwrap()).unwrap();
    let pool = ProjectPool::connect(vec![engine_a, engine_b])
        .await
        .unwrap();
    let catalog = LiveCatalog::new(initial, runtime);
    exercise_catalog_revision_consensus(&pool, &catalog, &a, &b).await;
    assert_eq!(a.called.load(Ordering::SeqCst), 0);
    assert_eq!(b.called.load(Ordering::SeqCst), 0);
    task_a.abort();
    task_b.abort();
}
