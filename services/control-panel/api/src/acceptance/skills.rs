use super::*;

fn approved_skills_import_files() -> std::collections::BTreeMap<String, Vec<u8>> {
    [
        (".agents/plugins/marketplace.json",
            r#"{"plugins":[{"name":"fixture","source":{"source":"local","path":"plugins/fixture"}}]}"#),
        ("plugins/fixture/plugin.json", r#"{"name":"fixture","version":"1","skills":"skills"}"#),
        ("plugins/fixture/skills/demo/SKILL.md",
            "---\nname: demo\ndescription: Fixture skill\n---\nApproved instructions.\n"),
    ].into_iter().map(|(path, data)|
        (path.to_owned(), data.as_bytes().to_vec())).collect()
}

async fn register_approved_skill_source(f: &Fixture) -> Value {
    let source = json!({"id":"fixture","kind":"github",
        "repository":"example/workflows","marketplace_root":""});
    let created = f
        .mutate(
            reqwest::Method::POST,
            "/skills/sources",
            source,
            StatusCode::OK,
        )
        .await;
    assert_eq!(created["generation"], 0);
    created
}

async fn seed_approved_skills_fixture(f: &Fixture) -> String {
    use briareus_skills_registry::{SourceSpec, import_files};
    let created = register_approved_skill_source(f).await;
    let source: SourceSpec = serde_json::from_value(created["source"].clone()).unwrap();
    let snapshot = import_files(source, "b".repeat(40), approved_skills_import_files()).unwrap();
    let digest = snapshot.digest().unwrap();
    let stored = f
        .skills_store
        .replace_content("fixture", 0, snapshot)
        .await
        .unwrap();
    assert_eq!(stored.active.as_deref(), Some(digest.as_str()));
    digest
}

fn approved_skill_source_request() -> Value {
    json!({"id":"fixture","kind":"github",
        "repository":"example/workflows","marketplace_root":""})
}

async fn assert_anonymous_skill_registration_denied(f: &Fixture) {
    let response = f
        .http
        .post(format!("{}{API}/skills/sources", f.base))
        .json(&approved_skill_source_request())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn skills_admin_and_private_reader_boundary() {
    let fixture = Fixture::start().await;
    assert_anonymous_skill_registration_denied(&fixture).await;
    let digest = seed_approved_skills_fixture(&fixture).await;
    check_skills_private_reads(&fixture, &digest).await;
    check_skills_disable(&fixture, &digest).await;
    check_skills_reenable(&fixture).await;
}

fn private_skill_sources(f: &Fixture) -> String {
    format!("{}/internal/skills/sources", f.base)
}

fn private_skill_read_url(f: &Fixture, digest: &str) -> String {
    format!(
        "{}/fixture/read?revision={digest}&package=fixture&name=demo&path=SKILL.md",
        private_skill_sources(f)
    )
}

async fn assert_private_skill_sources_authorized(f: &Fixture) {
    let source = private_skill_sources(f);
    let unauthorized = f.http.get(&source).bearer_auth(TOKEN).send().await.unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let response = f
        .http
        .get(&source)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()[0]["source"],
        "fixture"
    );
}

async fn assert_approved_skills_review(f: &Fixture, digest: &str) {
    let review = f
        .get(&format!("/skills/sources/fixture/review?revision={digest}"))
        .await;
    assert_eq!(review[0]["name"], "demo");
}

async fn assert_private_approved_skill_read(f: &Fixture, digest: &str) {
    let response = f
        .http
        .get(private_skill_read_url(f, digest))
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.json::<Value>().await.unwrap()["data"]
            .as_str()
            .unwrap()
            .contains("Approved instructions.")
    );
}

async fn check_skills_private_reads(f: &Fixture, digest: &str) {
    assert_private_skill_sources_authorized(f).await;
    assert_approved_skills_review(f, digest).await;
    assert_private_approved_skill_read(f, digest).await;
}

const SKILL_VISIBILITY: &str = "/skills/sources/fixture/visibility";

async fn change_skill_visibility(
    f: &Fixture,
    generation: u64,
    target: Value,
    enabled: bool,
    expected: StatusCode,
) -> Value {
    f.mutate(
        reqwest::Method::PUT,
        SKILL_VISIBILITY,
        json!({
            "generation":generation,"target":target,"enabled":enabled,
        }),
        expected,
    )
    .await
}

async fn disable_fixture_skill(f: &Fixture) {
    let disabled = change_skill_visibility(
        f,
        1,
        json!({"kind":"skill","package":"fixture","name":"demo"}),
        false,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        disabled["settings"]["disabled_skills"],
        json!(["fixture/demo"])
    );
}

async fn assert_disabled_skill_absent_from_bootstrap(f: &Fixture) {
    let bootstrap = format!("{}/fixture/bootstrap", private_skill_sources(f));
    let response: Value = f
        .http
        .get(&bootstrap)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["skills"], json!([]));
}

async fn disable_source_and_package(f: &Fixture) {
    change_skill_visibility(
        f,
        2,
        json!({"kind":"skill","package":"fixture","name":"demo"}),
        true,
        StatusCode::OK,
    )
    .await;
    change_skill_visibility(
        f,
        3,
        json!({"kind":"package","package":"fixture"}),
        false,
        StatusCode::OK,
    )
    .await;
    change_skill_visibility(f, 4, json!({"kind":"source"}), false, StatusCode::OK).await;
}

async fn check_skills_disable(f: &Fixture, digest: &str) {
    disable_fixture_skill(f).await;
    assert_disabled_skill_absent_from_bootstrap(f).await;
    disable_source_and_package(f).await;
    let response = f
        .http
        .get(private_skill_read_url(f, digest))
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

async fn restore_source_and_package(f: &Fixture) {
    change_skill_visibility(f, 5, json!({"kind":"source"}), true, StatusCode::OK).await;
    change_skill_visibility(
        f,
        6,
        json!({"kind":"package","package":"fixture"}),
        true,
        StatusCode::OK,
    )
    .await;
}

async fn assert_restored_skill_is_visible(f: &Fixture) {
    let bootstrap = format!("{}/fixture/bootstrap", private_skill_sources(f));
    let visible: Value = f
        .http
        .get(bootstrap)
        .bearer_auth(SERVICE)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(visible["skills"].as_array().unwrap().len(), 1);
}

async fn assert_skills_revision_conflicts(f: &Fixture) {
    change_skill_visibility(
        f,
        7,
        json!({"kind":"package","package":"not-in-source"}),
        true,
        StatusCode::NOT_FOUND,
    )
    .await;
    change_skill_visibility(f, 6, json!({"kind":"source"}), true, StatusCode::CONFLICT).await;
    assert_eq!(f.skills_store.info("fixture").await.unwrap().generation, 7);
}

async fn check_skills_reenable(f: &Fixture) {
    restore_source_and_package(f).await;
    assert_restored_skill_is_visible(f).await;
    assert_skills_revision_conflicts(f).await;
}

async fn assert_local_skill_source_rejected(f: &Fixture) {
    let local = f
        .mutate(
            reqwest::Method::POST,
            "/skills/sources",
            json!({
                "id":"local-fixture","kind":"local","repository":"","marketplace_root":""
            }),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    assert!(local.get("error").is_some());
}

async fn assert_retired_skill_editor_routes_absent(f: &Fixture) {
    for (method, path) in [
        (reqwest::Method::POST, "/skills/sources/fixture/stage"),
        (reqwest::Method::POST, "/skills/sources/fixture/draft"),
        (reqwest::Method::POST, "/skills/sources/fixture/activate"),
        (reqwest::Method::PUT, "/skills/sources/fixture/settings"),
        (reqwest::Method::POST, "/skills/sources/fixture/export"),
        (reqwest::Method::DELETE, "/skills/sources/fixture/revision"),
        (reqwest::Method::GET, "/skills/permissions"),
        (reqwest::Method::PUT, "/skills/permissions/client"),
    ] {
        let response = f
            .req(method, path)
            .json(&json!({"generation":0}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn skills_retired_local_editor_policy_and_export_routes_fail_closed() {
    let fixture = Fixture::start().await;
    assert_local_skill_source_rejected(&fixture).await;
    assert_retired_skill_editor_routes_absent(&fixture).await;
    assert_eq!(fixture.get("/skills/sources").await, json!([]));
}

async fn assert_external_skills_bearers_rejected(f: &Fixture) {
    for (method, path) in [
        (reqwest::Method::GET, "/skills/sources"),
        (reqwest::Method::POST, "/skills/sources/fixture/import"),
        (reqwest::Method::POST, "/skills/sources/fixture/sync"),
        (reqwest::Method::PUT, "/skills/sources/fixture/visibility"),
    ] {
        let response = f
            .http
            .request(method, format!("{}{API}{path}", f.base))
            .bearer_auth(TOKEN)
            .header("Origin", ORIGIN)
            .json(&json!({"generation":0,"target":{"kind":"source"},"enabled":true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
}

async fn assert_forged_skills_operator_rejected(f: &Fixture) {
    use briareus_skills_contracts::*;
    let bogus = f
        .req(reqwest::Method::POST, "/skills/sources/fixture/import")
        .header(SKILLS_OPERATOR_HEADER, principal_key("forged", "operator"))
        .json(&json!({"generation":0}))
        .send()
        .await
        .unwrap();
    assert_eq!(bogus.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn skills_mutating_routes_reject_external_bearers_and_fake_operator() {
    let fixture = Fixture::start().await;
    assert_external_skills_bearers_rejected(&fixture).await;
    assert_forged_skills_operator_rejected(&fixture).await;
    assert_eq!(fixture.get("/skills/sources").await, json!([]));
}
