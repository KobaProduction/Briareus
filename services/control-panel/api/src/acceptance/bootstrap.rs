use super::*;

async fn metadata(headers: HeaderMap) -> Response {
    assert_eq!(headers["host"], "gateway:8000");
    assert_eq!(headers["authorization"], format!("Bearer {SERVICE}"));
    Json(json!({"version":1,"node_id":"fixture-node","public_origin":ORIGIN})).into_response()
}
async fn verify(headers: HeaderMap, Json(v): Json<Value>) -> Response {
    assert_eq!(headers["authorization"], format!("Bearer {SERVICE}"));
    let token = v["token"].as_str().unwrap_or("");
    if token == "denied" {
        return StatusCode::FORBIDDEN.into_response();
    }
    if token != "fixture-short" && token != TOKEN && token != SKILL_PANEL_TOKEN {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"version":1,"node_id":"fixture-node","subject":"fixture-sub","username":"fixture","display_name":"Fixture User","roles":["fixture-node"],"expires_at":chrono::Utc::now().timestamp()+if token=="fixture-short"{2}else{120},"client_id":"fixture","scopes":["openid"]})).into_response()
}

type MockGrafanaPolicy = Arc<Mutex<briareus_grafana_policy::Policy>>;

pub(super) fn service_fixture_authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        == Some(format!("Bearer {SERVICE}").as_str())
}

async fn grafana_fixture_get(
    axum::extract::State(state): axum::extract::State<MockGrafanaPolicy>,
    headers: HeaderMap,
) -> Response {
    if !service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(briareus_grafana_policy::Snapshot::from_policy(
        state.lock().await.clone(),
    ))
    .into_response()
}

async fn grafana_fixture_put(
    axum::extract::State(state): axum::extract::State<MockGrafanaPolicy>,
    headers: HeaderMap,
    Json(update): Json<briareus_grafana_policy::PolicyUpdate>,
) -> Response {
    if !service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut current = state.lock().await;
    match update.apply(&current) {
        Ok(next) => {
            *current = next.clone();
            Json(briareus_grafana_policy::Snapshot::from_policy(next)).into_response()
        }
        Err(briareus_grafana_policy::UpdateError::Conflict) => StatusCode::CONFLICT.into_response(),
        Err(briareus_grafana_policy::UpdateError::Invalid) => {
            StatusCode::UNPROCESSABLE_ENTITY.into_response()
        }
    }
}

async fn start_grafana_fixture(
    token: &ServiceToken,
) -> (
    crate::grafana_policy::GrafanaPolicyClient,
    tokio::task::JoinHandle<()>,
) {
    // The real Grafana storage and HTTP route are tested by its Hand owner.
    let state: MockGrafanaPolicy =
        Arc::new(Mutex::new(briareus_grafana_policy::Policy::core_read_only()));
    let router = Router::new()
        .route(
            briareus_grafana_policy::MANAGEMENT_PATH,
            get(grafana_fixture_get).put(grafana_fixture_put),
        )
        .with_state(state);
    let (origin, task) = serve(router).await;
    let client = crate::grafana_policy::GrafanaPolicyClient::at(token, &origin).unwrap();
    (client, task)
}

async fn start_identity_fixture() -> (GatewayIdentity, ServiceToken, tokio::task::JoinHandle<()>) {
    let router = Router::new()
        .route("/internal/identity/v1/metadata", get(metadata))
        .route("/internal/identity/v1/verify", post(verify));
    let (origin, task) = serve(router).await;
    let token = ServiceToken::new(SERVICE).unwrap();
    let identity = GatewayIdentity::connect_at(&token, &origin).await.unwrap();
    (identity, token, task)
}

struct McpFixture {
    provider: ProviderFixture,
    active: ActiveHands,
    directory: Directory,
    hands: Hands,
    task: tokio::task::JoinHandle<()>,
}

async fn serve_fixture_provider(
    provider: ProviderFixture,
) -> (String, tokio::task::JoinHandle<()>) {
    let app = private_mcp_router(
        provider.clone(),
        ServiceIdentity::new("fixture", "Fixture", "svc").unwrap(),
        "fixture".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    serve(
        app.merge(super::ghidra_reads::routes(provider.clone()))
            .route("/internal/ghidra/v1/assignments", get(assignments))
            .route("/internal/ghidra/v1/restart", post(restart)),
    )
    .await
}

async fn assignments(headers: HeaderMap) -> Response {
    if !service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"workers":[{"worker_index":0,"project_id":"ghp_fixture","assignment_token":"current"}]})).into_response()
}

async fn restart(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !service_fixture_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if body != json!({"worker_index":0,"project_id":"ghp_fixture","assignment_token":"current"}) {
        return StatusCode::CONFLICT.into_response();
    }
    Json(json!({"worker_index":0,"restarted":true,"recovered":true,"previous_project_id":"ghp_fixture"})).into_response()
}

fn fixture_directory() -> (ActiveHands, Directory) {
    let active = Arc::new(Mutex::new(BTreeSet::from([
        "server".into(),
        "ghidra".into(),
        "playwright".into(),
    ])));
    (active.clone(), Directory::fixture(active))
}

impl McpFixture {
    async fn start(server: Option<&str>) -> Self {
        let provider = ProviderFixture::default();
        *provider.idle.lock().await = 300.0;
        let (origin, task) = serve_fixture_provider(provider.clone()).await;
        let (active, directory) = fixture_directory();
        let mock = format!("{origin}/mcp");
        let hands = Hands::fixture(directory.clone(), server.unwrap_or(&mock));
        Self {
            provider,
            active,
            directory,
            hands,
            task,
        }
    }
}

async fn start_skills_fixture(
    root: &std::path::Path,
    token: &ServiceToken,
) -> (
    crate::skills::SkillsClient,
    briareus_skills_registry::SkillStore,
    tokio::task::JoinHandle<()>,
) {
    let db = briareus_skills_registry::database::Database::connect(
        briareus_skills_registry::database::DatabaseSettings::Sqlite(root.join("skills.sqlite")),
    )
    .await
    .unwrap();
    db.initialize_empty().await.unwrap();
    let store = briareus_skills_registry::SkillStore::new(db);
    let router = briareus_skills_registry::routes::router(store.clone(), SERVICE).unwrap();
    let (origin, task) = serve(router).await;
    let client = crate::skills::SkillsClient::at(token, &origin).unwrap();
    (client, store, task)
}

fn fixture_telemetry() -> Telemetry {
    Telemetry::new(&briareus_telemetry::TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-control-panel-api".into(),
        scope: "control-panel-api".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

struct FixtureSources {
    identity: GatewayIdentity,
    token: ServiceToken,
    mcp: McpFixture,
    skills: crate::skills::SkillsClient,
    skills_store: briareus_skills_registry::SkillStore,
    grafana_policy: crate::grafana_policy::GrafanaPolicyClient,
    tasks: [tokio::task::JoinHandle<()>; 3],
}

impl FixtureSources {
    async fn start(root: &std::path::Path, server: Option<&str>) -> Self {
        let (identity, token, identity_task) = start_identity_fixture().await;
        let mcp = McpFixture::start(server).await;
        let (skills, skills_store, skills_task) = start_skills_fixture(root, &token).await;
        let (grafana_policy, grafana_task) = start_grafana_fixture(&token).await;
        Self {
            identity,
            token,
            mcp,
            skills,
            skills_store,
            grafana_policy,
            tasks: [identity_task, skills_task, grafana_task],
        }
    }

    fn core(&self, db: &Database) -> InternalState {
        let cipher = CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap();
        InternalState {
            accounts: Accounts::new(db.clone(), cipher.clone()),
            policies: Policies::new(db.clone(), cipher),
            skills: self.skills.clone(),
            grafana_policy: self.grafana_policy.clone(),
            token: self.token.clone(),
            events: Events::local(),
        }
    }

    fn dependencies(
        &self,
        db: &Database,
        root: &std::path::Path,
    ) -> crate::admin::AdminDependencies {
        crate::admin::AdminDependencies {
            identity: self.identity.clone(),
            directory: self.mcp.directory.clone(),
            hands: self.mcp.hands.clone(),
            files: Files::new(root.join("workspace"), 1024 * 1024).unwrap(),
            snapshots: Snapshots::new(db.clone()),
            telemetry: fixture_telemetry(),
        }
    }

    fn admin_state(&self, db: &Database, root: &std::path::Path) -> AdminState {
        AdminState::new(self.core(db), self.dependencies(db, root))
    }
}

struct FixtureBootstrap {
    root: tempfile::TempDir,
    db: Database,
    sources: FixtureSources,
    admin: AdminState,
    base: String,
    api_task: tokio::task::JoinHandle<()>,
}

impl FixtureBootstrap {
    fn owner_parts(
        sources: FixtureSources,
        api_task: tokio::task::JoinHandle<()>,
    ) -> (
        McpFixture,
        briareus_skills_registry::SkillStore,
        Vec<tokio::task::JoinHandle<()>>,
    ) {
        let FixtureSources {
            mcp,
            skills_store,
            tasks,
            ..
        } = sources;
        let [identity_task, skills_task, grafana_task] = tasks;
        let mut tasks = vec![identity_task];
        // Preserve the five independent fixtures' teardown ownership.
        tasks.push(api_task);
        tasks.push(skills_task);
        tasks.push(grafana_task);
        (mcp, skills_store, tasks)
    }

    fn finish(self) -> Fixture {
        let (mcp, skills_store, mut tasks) = Self::owner_parts(self.sources, self.api_task);
        tasks.insert(1, mcp.task);
        Fixture {
            root: self.root,
            db: self.db,
            admin: self.admin,
            base: self.base,
            http: Client::builder().no_proxy().build().unwrap(),
            active: mcp.active,
            provider: mcp.provider,
            skills_store,
            gateway_records: Arc::new(Mutex::new(Vec::new())),
            tasks,
        }
    }
}

impl Fixture {
    pub(super) async fn start_at(server: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = fixture_database(root.path()).await;
        let sources = FixtureSources::start(root.path(), server).await;
        let admin = sources.admin_state(&db, root.path());
        let (base, api_task) = serve(runtime::app(admin.clone())).await;
        FixtureBootstrap {
            root,
            db,
            sources,
            admin,
            base,
            api_task,
        }
        .finish()
    }
}
