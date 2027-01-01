//! Opt-in, destructive only to the explicitly selected disposable editor fixture.
use super::*;

pub(super) const BOOT: &str = "/Boot/program.bin";
const LIB: &str = "/Library/program.bin";
pub(super) const MAIN: &str = "ram:00000010";
const EXTERNAL: &str = "ram:00000000";

pub(super) fn endpoint() -> String {
    let url = std::env::var("GHIDRA_EDITOR_TEST_MCP").unwrap();
    let parsed = reqwest::Url::parse(&url).unwrap();
    assert_eq!(parsed.scheme(), "http");
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert_eq!(parsed.path(), "/mcp");
    url
}

pub(super) async fn project(f: &Fixture) -> String {
    let root = std::env::var("GHIDRA_MCP_PROJECT_ROOT").unwrap();
    let nonce = root.strip_prefix("/tmp/ghidra-panel-").unwrap();
    assert!(nonce.len() >= 8 && nonce.chars().all(|c| c.is_ascii_alphanumeric()));
    let list = f
        .admin
        .hands
        .call("ghidra", "list_projects", json!({}))
        .await
        .unwrap();
    assert_eq!(list["count"], 1);
    let entry = &list["projects"][0];
    assert_eq!(entry["path"], format!("{root}/editor.gpr"));
    assert_eq!(entry["session"], "available");
    format!(
        "/analysis/projects/{}",
        entry["project_id"].as_str().unwrap()
    )
}

pub(super) async fn write(f: &Fixture, api: &str, body: Value) -> Value {
    f.mutate(reqwest::Method::POST, api, body, StatusCode::OK)
        .await
}

pub(super) async fn open_boot(f: &Fixture, project: &str) {
    let status = f.get(&format!("{project}/save-status")).await;
    write(
        f,
        &format!("{project}/program/open"),
        json!({"path":BOOT, "session_generation":status["session_generation"]}),
    )
    .await;
}

async fn detail(f: &Fixture, api: &str, program: &str, address: &str) -> Value {
    f.get(&format!(
        "{api}/function?program={program}&address={address}"
    ))
    .await
}

async fn lookup(f: &Fixture, api: &str) -> Value {
    let rows = f
        .get(&format!("{api}/functions?program={BOOT}&q=CollectReadings"))
        .await;
    assert_eq!(rows["functions"].as_array().unwrap().len(), 1);
    let row = &rows["functions"][0];
    assert_eq!(row["name"], "CollectReadings");
    let view = detail(f, api, BOOT, row["address"].as_str().unwrap()).await;
    assert_eq!(rows["file_id"], view["file_id"]);
    assert_eq!(view["address"], MAIN);
    assert_eq!(view["calls"].as_array().unwrap().len(), 2);
    for link in view["calls"].as_array().unwrap() {
        assert_eq!(link["name"], "ReadTemperature");
        assert_eq!(link["address"], "ram:00000020");
        assert_eq!(link["program"], BOOT);
        assert!(link["line"].is_number());
    }
    view
}

async fn follow_external(f: &Fixture, api: &str) {
    let source = detail(f, api, BOOT, EXTERNAL).await;
    let pending = &source["calls"][0];
    assert_eq!(pending["reason"], "program_closed", "{source}");
    assert_eq!(pending["program"], LIB);
    assert!(pending["address"].is_null());
    open_external(f, api, &source).await;
    let source = detail(f, api, BOOT, EXTERNAL).await;
    let call = &source["calls"][0];
    assert_eq!(call["kind"], "external");
    assert_eq!(call["program"], LIB);
    assert_eq!(call["address"], "ram:00000001", "{source}");
    let target = detail(f, api, LIB, call["address"].as_str().unwrap()).await;
    assert_eq!(target["name"], "ReadTicks");
    assert_eq!(target["file_id"], pending["file_id"]);
    assert_eq!(call["file_id"], target["file_id"]);
}

async fn open_external(f: &Fixture, api: &str, source: &Value) {
    let open = format!("{api}/open");
    f.mutate(
        reqwest::Method::POST,
        &open,
        json!({"path":LIB, "session_generation":"stale"}),
        StatusCode::CONFLICT,
    )
    .await;
    let unchanged = detail(f, api, BOOT, EXTERNAL).await;
    assert_eq!(unchanged["calls"][0]["reason"], "program_closed");
    write(
        f,
        &open,
        json!({"path":LIB, "session_generation":source["session_generation"]}),
    )
    .await;
}

async fn reject_stale_symbols(f: &Fixture, api: &str, view: &Value) {
    for (path, mut args) in symbol_cases() {
        let path = format!("{api}/{path}");
        args["program"] = json!(BOOT);
        args["file_id"] = json!("replaced-file");
        args["address"] = json!(MAIN);
        args["session_generation"] = view["session_generation"].clone();
        f.mutate(reqwest::Method::POST, &path, args, StatusCode::CONFLICT)
            .await;
    }
    let path = format!("{api}/function/variable/rename");
    let missing = json!({"file_id":view["file_id"],"session_generation":view["session_generation"],"program":BOOT,"address":MAIN,
        "old_name":"no_such_variable","new_name":"renamed"});
    f.mutate(reqwest::Method::POST, &path, missing, StatusCode::CONFLICT)
        .await;
}

fn symbol_cases() -> [(&'static str, Value); 4] {
    [
        ("label", json!({"name":"ExampleLabel"})),
        (
            "function/prototype",
            json!({"prototype":"void CollectReadings(void)","expected_prototype":"int CollectReadings(void)"}),
        ),
        (
            "function/variable",
            json!({"variable_name":"v","new_type":"int","expected_type":"short"}),
        ),
        (
            "function/variable/rename",
            json!({"old_name":"v","new_name":"renamed"}),
        ),
    ]
}

async fn comment(f: &Fixture, api: &str, view: &Value) {
    let path = format!("{api}/function/comments");
    let read = format!("{path}?program={BOOT}&address={MAIN}");
    let old = f.get(&read).await;
    assert_eq!(old["file_id"], view["file_id"]);
    let change = json!({"file_id":view["file_id"],"session_generation":view["session_generation"],"program":BOOT,"address":MAIN,
        "type":"pre","comment":"screen\nreading","previous":old["pre"].as_str().unwrap_or("")});
    write(f, &path, change.clone()).await;
    f.mutate(reqwest::Method::POST, &path, change, StatusCode::CONFLICT)
        .await;
    let updated = f.get(&read).await;
    assert_eq!(updated["pre"], "screen\nreading");
}

async fn rename(f: &Fixture, api: &str, view: &Value) {
    let body = json!({"file_id":view["file_id"],"session_generation":view["session_generation"],"program":BOOT,"address":MAIN,
        "old_name":view["name"],"new_name":"CollectSensorReadings"});
    let path = format!("{api}/function/rename-at");
    write(f, &path, body.clone()).await;
    let renamed = detail(f, api, BOOT, MAIN).await;
    assert_eq!(renamed["name"], "CollectSensorReadings");
    f.mutate(reqwest::Method::POST, &path, body, StatusCode::CONFLICT)
        .await;
}

async fn annotate(f: &Fixture, api: &str) {
    let path = format!("{api}/function/annotation");
    let read = format!("{path}?program={BOOT}&address={MAIN}");
    let note = f.get(&read).await;
    assert_eq!(note["raw_name"], "CollectSensorReadings");
    let change = json!({"file_id":note["file_id"],"session_generation":note["session_generation"],"program":BOOT,"address":MAIN,
        "revision":note["revision"],"name":"read_sensor_pair","description":"Read the sensor twice.",
        "expected_native_name":note["raw_name"],"confidence":"hypothesis",
        "evidence":{"kind":"manual","reference":"fixture"},"replace_existing_comment":false});
    let result = write(f, &path, change.clone()).await;
    assert_eq!(result["readback_verified"], true);
    f.mutate(reqwest::Method::POST, &path, change, StatusCode::CONFLICT)
        .await;
    let updated = f.get(&read).await;
    assert_eq!(updated["raw_name"], "read_sensor_pair__GUESS");
    assert_ne!(updated["revision"], note["revision"]);
}

async fn protect_evidence(f: &Fixture, api: &str, view: &Value) {
    let path = format!("{api}/function/comments");
    let now = f
        .get(&format!("{path}?program={BOOT}&address={MAIN}"))
        .await;
    assert!(
        now["plate"]
            .as_str()
            .unwrap()
            .starts_with("BRIAREUS_EVIDENCE_V1:")
    );
    let change = json!({"file_id":now["file_id"],"session_generation":view["session_generation"],"program":BOOT,"address":MAIN,
        "type":"plate","comment":"","previous":now["plate"]});
    f.mutate(reqwest::Method::POST, &path, change, StatusCode::CONFLICT)
        .await;
}

pub(super) async fn release(f: &Fixture, project: &str) {
    let status = f.get(&format!("{project}/save-status")).await;
    let generation = status["session_generation"]
        .as_str()
        .expect("active fixture session");
    write(
        f,
        &format!("{project}/release"),
        json!({"session_generation":generation}),
    )
    .await;
}

async fn verify_after_reopen(f: &Fixture, project: &str, api: &str) {
    write(f, &format!("{project}/open"), json!({})).await;
    open_boot(f, project).await;
    let read = format!("{api}/function/annotation?program={BOOT}&address={MAIN}");
    let evidence = f.get(&read).await;
    assert_eq!(evidence["raw_name"], "read_sensor_pair__GUESS");
    assert_eq!(evidence["managed"], true);
    let read = format!("{api}/function/comments?program={BOOT}&address={MAIN}");
    assert_eq!(f.get(&read).await["pre"], "screen\nreading");
    release(f, project).await;
}

#[tokio::test]
#[ignore = "Requires an isolated editor.gpr with /Boot and /Library programs, changes fixture annotations"]
async fn authenticated_editor_against_disposable_ghidra() {
    let f = Fixture::start_at(Some(&endpoint())).await;
    let project = project(&f).await;
    let api = format!("{project}/program");
    write(&f, &format!("{project}/open"), json!({})).await;
    open_boot(&f, &project).await;
    let view = lookup(&f, &api).await;
    follow_external(&f, &api).await;
    reject_stale_symbols(&f, &api, &view).await;
    comment(&f, &api, &view).await;
    rename(&f, &api, &view).await;
    annotate(&f, &api).await;
    protect_evidence(&f, &api, &view).await;
    verify_save(&f, &api, &view).await;
    release(&f, &project).await;
    verify_after_reopen(&f, &project, &api).await;
    f.db.close().await;
}

async fn verify_save(f: &Fixture, api: &str, view: &Value) {
    let save = json!({"program":BOOT,"file_id":view["file_id"],"session_generation":view["session_generation"]});
    write(f, &format!("{api}/save"), save.clone()).await;
    let mut stale = save;
    stale["session_generation"] = json!("another-session");
    f.mutate(
        reqwest::Method::POST,
        &format!("{api}/save"),
        stale,
        StatusCode::CONFLICT,
    )
    .await;
}
