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
    use briareus_guidance::instructions::{ADMIN_PATH, OWNER_HEADER};
    let path = reqwest::Url::parse(url).unwrap().join(ADMIN_PATH).unwrap();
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
    for name in ["get_help", "read_skill_first"] {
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
    rejected(bob, "read_skill_first", json!({"tool":"firmware_read"})).await;
    rejected(bob, "get_help", json!({"project_id":"x"})).await;
}

async fn assert_catalog(alice: &Client, bob: &Client) {
    let tools = alice.peer().list_all_tools().await.unwrap();
    assert_eq!(tools[0].name, "read_skill_first");
    assert_eq!(
        tools
            .iter()
            .filter(|t| t.name == "read_skill_first")
            .count(),
        1
    );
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
        .join(briareus_guidance::instructions::ADMIN_PATH)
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
    assert_eq!(save(url, "", json!([entry(&"x".repeat(4097))])).await, 422);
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
    let basic = call(bob, "read_skill_first", json!({})).await;
    assert_eq!(basic["guide"], GUIDE.markdown);
    assert_eq!(
        basic["guidance"]["layers"][0]["entries"][0]["text"],
        "personal"
    );
    assert_eq!(call(bob, "get_help", json!({})).await, basic);
    assert!(
        call(guest, "read_skill_first", json!({}))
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
    assert_eq!(std::env::var("POSTGRES_DATABASE").unwrap(), "test_guidance");
    assert_eq!(std::env::var("POSTGRES_HOST").unwrap(), "127.0.0.1");
    assert_eq!(
        std::env::var("ANALYZER_G_SETTINGS_BACKEND").unwrap(),
        "postgresql"
    );
    let open = || Store::from_env("test", VocabularyMode::Command);
    exercise(open().await.unwrap()).await;
    let reopened = open().await.unwrap();
    let Store::Postgres(pool) = &reopened else {
        panic!()
    };
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM analysis_g.guidance_audit")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 6);
    verify_reopened_guidance(&reopened).await;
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
