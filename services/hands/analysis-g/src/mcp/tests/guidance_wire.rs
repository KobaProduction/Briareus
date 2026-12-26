use super::*;
use crate::{
    guidance::Guidance,
    settings::{Snapshot, Store},
};
use briareus_guidance::{Authority, HEADER};

type Client = RunningService<RoleClient, ()>;

async fn connect(url: &str, proof: &str) -> Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(HEADER, proof.parse().unwrap());
    let transport = StreamableHttpClientTransport::with_client(
        reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap(),
        StreamableHttpClientTransportConfig::with_uri(url.to_owned())
            .reinit_on_expired_session(false),
    );
    ().serve(transport).await.unwrap()
}

async fn call(client: &Client, name: &'static str, args: Value) -> Value {
    let result = client
        .peer()
        .call_tool(WireFixture::request(name, args))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{:?}", result.content);
    result.structured_content.unwrap()
}

async fn rejected(client: &Client, name: &'static str, args: Value) {
    let result = client
        .peer()
        .call_tool(WireFixture::request(name, args))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
}

fn entry(text: &str) -> Value {
    json!({"name":"Note","kind":"prompt","text":text,"enabled":true})
}

async fn setup(store: &Store) -> (String, Backend, JoinHandle<()>, JoinHandle<()>, Native) {
    let native = Native::new();
    native.catalog_generation.store(1, Ordering::SeqCst);
    let (backend, upstream) = start_upstream(native.clone()).await;
    let handler = Analyzer {
        backend: backend.clone(),
        telemetry: fixture_telemetry(),
        guidance: Guidance::new(store, "fixture-key", "test"),
    };
    let admin = handler.guidance.router(backend.clone(), "fixture-admin");
    let router = private_mcp_router(
        handler,
        service_identity("analysis-g"),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let (url, server) = serve_loopback(router.merge(admin)).await;
    (url, backend, upstream, server, native)
}

fn panel(url: &str, method: reqwest::Method, who: &str, query: &str) -> reqwest::RequestBuilder {
    use briareus_guidance::instructions::OWNER_HEADER;
    let path = reqwest::Url::parse(url)
        .unwrap()
        .join("/internal/analysis-g/v1/guidance")
        .unwrap();
    reqwest::Client::new()
        .request(method, format!("{path}{query}"))
        .header(OWNER_HEADER, briareus_guidance::owner_key(who))
        .bearer_auth("fixture-admin")
}

async fn save(url: &str, query: &str, entries: Value) -> u16 {
    panel(url, reqwest::Method::PUT, "bob", query)
        .json(&json!({"entries":entries}))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn assert_catalog_rejections(bob: &Client, tools: &[rmcp::model::Tool]) {
    for name in ["get_help"] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        assert_eq!(json!(tool)["annotations"]["readOnlyHint"], true);
        assert!(tool.input_schema["properties"].get("for_edit").is_none());
        rejected(bob, name, json!({"for_edit":true})).await;
    }
    rejected(
        bob,
        "configure_help",
        json!({"entries":[],"expected_revision":0}),
    )
    .await;
    rejected(bob, "get_help", json!({"project_id":"x"})).await;
}

async fn assert_catalog(alice: &Client, bob: &Client) {
    let tools = alice.peer().list_all_tools().await.unwrap();
    assert_eq!(tools[0].name, "get_help");
    assert!(!tools.iter().any(|t| t.name == "read_skill_first"));
    assert!(!tools.iter().any(|t| t.name == "configure_help"));
    assert_catalog_rejections(bob, &tools).await;
}

async fn assert_forbidden_guidance_field(url: &str, field: &str) {
    let mut bad = json!({"entries":[entry("bad")]});
    bad[field] = json!("override");
    assert_eq!(
        panel(url, reqwest::Method::PUT, "bob", "")
            .json(&bad)
            .send()
            .await
            .unwrap()
            .status(),
        422
    );
}

async fn assert_forbidden_guidance_fields(url: &str) {
    for field in [
        "developer",
        "owner",
        "project_id",
        "user_id",
        "scope",
        "guide",
        "base",
    ] {
        assert_forbidden_guidance_field(url, field).await;
    }
}

async fn assert_private_admin(url: &str) {
    let unauth = reqwest::Url::parse(url)
        .unwrap()
        .join("/internal/analysis-g/v1/guidance")
        .unwrap();
    assert_eq!(reqwest::get(unauth).await.unwrap().status(), 401);
    let read = |query| panel(url, reqwest::Method::GET, "bob", query);
    let initial: Value = read("").send().await.unwrap().json().await.unwrap();
    assert_eq!(initial["developer"]["guide"], GUIDE.markdown);
    assert_eq!(initial["developer"]["instructions"], INSTRUCTIONS);
    assert!(initial["user"].get("revision").is_none());
    assert_forbidden_guidance_fields(url).await;
}

async fn assert_guidance_writes(url: &str) {
    assert_eq!(save(url, "?tool=unknown", json!([])).await, 422);
    assert_eq!(save(url, "", json!([entry(" ")])).await, 422);
    assert_eq!(
        save(
            url,
            "",
            json!([entry(
                &"x".repeat(briareus_guidance::budget::DEFAULT_LIMIT + 1)
            )])
        )
        .await,
        422
    );
    assert_eq!(save(url, "", json!([entry("personal")])).await, 200);
    assert_eq!(save(url, "", json!([])).await, 200);
    assert_eq!(save(url, "", json!([entry("personal")])).await, 200);
}

async fn assert_guidance_resource(bob: &Client) {
    let resource = bob
        .peer()
        .read_resource(ReadResourceRequestParams::new(GUIDE.uri))
        .await
        .unwrap();
    assert_eq!(json!(resource.contents)[0]["text"], GUIDE.markdown);
}

async fn assert_general_guidance(bob: &Client, guest: &Client) {
    let basic = call(bob, "get_help", json!({})).await;
    assert_eq!(basic["guide"], GUIDE.markdown);
    assert_eq!(
        basic["guidance"]["layers"][0]["entries"][0]["text"],
        "personal"
    );
    assert!(
        call(guest, "get_help", json!({}))
            .await
            .get("guidance")
            .is_none()
    );
    assert_guidance_resource(bob).await;
}

async fn assert_scoped_writes(url: &str) -> (&'static str, Value) {
    assert_eq!(
        save(url, "?tool=firmware_read", json!([entry("tool note")])).await,
        200
    );
    let query = "?tool=firmware_read&operation=get_firmware_guid_relations";
    let items = json!([entry("operation-specific"),{"name":"later","kind":"hint","text":"disabled","enabled":false}]);
    assert_eq!(save(url, query, items.clone()).await, 200);
    let draft: Value = panel(url, reqwest::Method::GET, "bob", query)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(draft["user"]["entries"], items);
    (query, draft)
}

async fn assert_scoped_legacy(alice: &Client, bob: &Client, selector: Value, reply: Value) {
    let legacy = call(
        bob,
        "diagnostics",
        json!({"topic":"help","subject":"firmware_read","operation":"get_firmware_guid_relations"}),
    )
    .await;
    assert_eq!(reply, legacy);
    let other = call(alice, "get_help", selector).await;
    assert_eq!(other["guidance"]["layers"], json!([]));
}

async fn assert_scoped_reads(alice: &Client, bob: &Client, draft: Value) {
    let selector = json!({"tool":"firmware_read","operation":"get_firmware_guid_relations"});
    let reply = call(bob, "get_help", selector.clone()).await;
    assert_eq!(reply["description"], draft["developer"]["description"]);
    assert_eq!(
        reply["guidance"]["layers"][1]["entries"][0]["text"],
        "tool note"
    );
    assert_eq!(
        reply["guidance"]["layers"][2]["entries"],
        json!([entry("operation-specific")])
    );
    assert_scoped_legacy(alice, bob, selector, reply).await;
}

async fn assert_guidance_limits(url: &str, query: &str) {
    assert_eq!(
        save(url, query, json!([entry("one"), entry("two")])).await,
        422
    );
    assert_eq!(save(url, query, json!([])).await, 200);
}

async fn finish_guidance_fixture(
    alice: Client,
    bob: Client,
    guest: Client,
    processes: (JoinHandle<()>, Backend, JoinHandle<()>),
) {
    let (server, backend, upstream) = processes;
    for c in [alice, bob, guest] {
        let _ = c.cancel().await;
    }
    server.abort();
    backend.close().await;
    upstream.abort();
}

async fn exercise(store: Store) {
    let (url, backend, upstream, server, native) = setup(&store).await;
    let signer = Authority::new("fixture-key", "test", "analysis-g").unwrap();
    let alice = connect(&url, &signer.issue("alice", u64::MAX).unwrap()).await;
    let bob = connect(&url, &signer.issue("bob", u64::MAX).unwrap()).await;
    let guest = connect_public_client(url.clone()).await;
    assert_catalog(&alice, &bob).await;
    assert_private_admin(&url).await;
    assert_guidance_writes(&url).await;
    assert_general_guidance(&bob, &guest).await;
    let (query, draft) = assert_scoped_writes(&url).await;
    assert_scoped_reads(&alice, &bob, draft).await;
    assert_guidance_limits(&url, query).await;
    assert_eq!(native.calls.load(Ordering::SeqCst), 0);
    finish_guidance_fixture(alice, bob, guest, (server, backend, upstream)).await;
}

#[tokio::test]
async fn only_caller_preferences_can_change_and_developer_guide_is_immutable() {
    exercise(Store::Fixture(Arc::new(tokio::sync::Mutex::new(
        Snapshot {
            vocabulary: VocabularyMode::Command,
        },
    ))))
    .await;
}

#[tokio::test]
#[ignore = "explicit disposable PostgreSQL fixture only"]
async fn guidance_postgres_roundtrip() {
    check_disposable_database();
    let open = || Store::from_env("test", VocabularyMode::Command);
    exercise(open().await.unwrap()).await;
    let reopened = open().await.unwrap();
    let Store::Postgres(pool) = &reopened else {
        panic!()
    };
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM analysis_g.agent_guidance_events")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 6);
    verify_reopened_guidance(&reopened).await;
    verify_retired_guidance(&reopened, pool).await;
}

fn check_disposable_database() {
    assert_eq!(std::env::var("POSTGRES_DATABASE").unwrap(), "test_guidance");
    assert_eq!(std::env::var("POSTGRES_HOST").unwrap(), "127.0.0.1");
    assert_eq!(
        std::env::var("ANALYZER_G_SETTINGS_BACKEND").unwrap(),
        "postgresql"
    );
}

async fn verify_reopened_guidance(reopened: &Store) {
    let (url, backend, upstream, server, _) = setup(reopened).await;
    let proof = Authority::new("fixture-key", "test", "analysis-g")
        .unwrap()
        .issue("bob", u64::MAX)
        .unwrap();
    let client = connect(&url, &proof).await;
    let reply = call(&client, "get_help", json!({"tool":"firmware_read"})).await;
    assert_eq!(reply["guidance"]["layers"].as_array().unwrap().len(), 2);
    let (a, b) = tokio::join!(
        save(&url, "?tool=get_help", json!([entry("first")])),
        save(&url, "?tool=get_help", json!([entry("second")]))
    );
    assert_eq!((a, b), (200, 200));
    let _ = client.cancel().await;
    server.abort();
    backend.close().await;
    upstream.abort();
}

async fn guidance_table(url: &str, user: &str) -> Value {
    panel(url, reqwest::Method::GET, user, "/tools")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn verify_retired_guidance(store: &Store, pool: &sqlx::PgPool) {
    let (url, backend, upstream, server, _) = setup(store).await;
    let repo =
        briareus_guidance::storage::GuidanceRepository::new(pool.clone(), "analysis_g").unwrap();
    seed_retired(&repo).await;
    verify_catalog(&url).await;
    verify_removal(&url).await;
    verify_personal_budget(&url, &repo).await;
    server.abort();
    backend.close().await;
    upstream.abort();
}

fn prompts(text: &str) -> Vec<briareus_guidance::instructions::Item> {
    serde_json::from_value(json!([entry(text)])).unwrap()
}

async fn seed_retired(repo: &briareus_guidance::storage::GuidanceRepository) {
    let bob = briareus_guidance::owner_key("bob");
    let entries = prompts("saved");
    repo.replace(&bob, "tool:gone", &entries).await.unwrap();
    repo.replace("__base__", "base:tool:gone", &entries)
        .await
        .unwrap();
}

async fn verify_catalog(url: &str) {
    let alice = guidance_table(url, "alice").await;
    let other = &alice["retired"][0];
    assert_eq!(other["name"], "tool:gone");
    assert_eq!(other["user"]["entries"], json!([]));
    let before = guidance_table(url, "bob").await;
    assert_eq!(before["retired"][0]["user"]["entries"][0]["text"], "saved");
    assert!(
        before["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "firmware_read"
                && row["base"]["entries"].as_array().unwrap().len() == 2)
    );
}
async fn verify_removal(url: &str) {
    let remove = |key| {
        panel(
            url,
            reqwest::Method::DELETE,
            "bob",
            &format!("/tools?target={key}&base=false"),
        )
    };
    assert_eq!(
        remove("tool:diagnostics").send().await.unwrap().status(),
        422
    );
    assert_eq!(remove("tool:gone").send().await.unwrap().status(), 200);
    let after = guidance_table(url, "bob").await;
    assert_eq!(after["retired"][0]["user"]["entries"], json!([]));
    assert_eq!(after["retired"][0]["base"]["entries"][0]["text"], "saved");
}

async fn verify_personal_budget(url: &str, repo: &briareus_guidance::storage::GuidanceRepository) {
    // Limits include generated defaults, even before a base layer is saved.
    assert!(repo.set_target_limit("tool:diagnostics", 1).await.is_err());
    let owner = briareus_guidance::owner_key("alice");
    let entries = prompts(&"a".repeat(220));
    repo.replace(&owner, "tool:diagnostics", &entries)
        .await
        .unwrap();
    assert_eq!(
        save(url, "?tool=diagnostics", json!([entry("short")])).await,
        200
    );
    let response = panel(url, reqwest::Method::PUT, "bob", "/base?tool=diagnostics")
        .json(&json!({"entries": [entry("shared")]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 422);
}
