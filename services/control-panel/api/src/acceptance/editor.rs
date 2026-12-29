use super::*;

const PROJECT: &str = "/analysis/projects/ghp_fixture/program";
const PROGRAM: &str = "/Boot/program.bin";
const TARGET: &str = "?program=%2FBoot%2Fprogram.bin&address=ram%3A00000010";

pub(super) fn reply(name: &str, args: &Value) -> Option<Value> {
    if args["project_id"] != "ghp_fixture" || args["program"] != PROGRAM {
        return None;
    }
    program_reply(name, args)
}

fn program_reply(name: &str, args: &Value) -> Option<Value> {
    let mut expected = json!({"address":"ram:00000010"});
    let result = match name {
        "list_functions_enhanced" => return search(args),
        "decompile_function" => {
            expected["address"] = args["address"].clone();
            expected["structured"] = json!(true);
            structured()
        }
        "get_function_by_address" => json!({"file_id":"first","session_generation":"s1",
            "program":PROGRAM,"name":"sum","signature":"legacy","prototype":"int sum(void)",
            "address_full":"ram:00000010"}),
        "get_comment" => json!({"file_id":"first","program":PROGRAM,"address_full":"ram:00000010",
            "plate":null,"pre":" prior\nline","post":null,"repeatable":null,"eol":null}),
        "read_function_evidence" => evidence(),
        _ => return write_reply(name, args),
    };
    (args == &qualified(expected)).then_some(result)
}

fn qualified(mut body: Value) -> Value {
    body["program"] = json!(PROGRAM);
    body["project_id"] = json!("ghp_fixture");
    body
}

fn evidence() -> Value {
    json!({"file_id":"first","revision":"r1","confidence":"unclassified","description":null,
        "raw_name":"sum","name":"sum","evidence":null,"managed":false,"verified_runtime_trace":false})
}

fn structured() -> Value {
    json!({"file_id":"first","session_generation":"s1","program":PROGRAM,"name":"sum","signature":"int sum(void)",
        "address":"ram:00000010","pseudocode":"return lib();",
        "calls":[{"name":"lib","site":"ram:00000011","program":"/Library/program.bin",
        "kind":"external","file_id":"library","reason":"program_closed","line":1,"start":7,"end":10}],
        "callers":[{"name":"other","file_id":"first","site":"ram:00000002","address":"ram:00000001","program":PROGRAM}],
        "calls_truncated":false,"callers_truncated":false})
}

fn search(args: &Value) -> Option<Value> {
    let expected = qualified(json!({"offset":100,"limit":101,"filter":"sum"}));
    let rows = vec![json!({"name":"sum","address":"00000010","address_full":"ram:00000010"}); 101];
    (args == &expected).then(
        || json!({"functions":rows,"session_generation":"s1","program":PROGRAM,"file_id":"first"}),
    )
}

fn write_reply(name: &str, args: &Value) -> Option<Value> {
    let mut expected = match name {
        "set_comment" => json!({"file_id":"first","address":"ram:00000010","type":"pre",
            "previous":" prior\nline","comment":""}),
        "rename_function" => json!({"file_id":"first","old_name":"ram:00000010",
            "expected_name":"sum","new_name":"compute_total"}),
        "annotate_function" => annotation(),
        _ => return None,
    };
    expected["session_generation"] = json!("s1");
    (args == &qualified(expected)).then(|| {
        json!({"status":"success","readback_verified":true,
        "autosave":{"queued":true,"session_generation":"s1"}})
    })
}

fn annotation() -> Value {
    json!({"file_id":"first","revision":"r1","address":"ram:00000010","expected_native_name":"sum",
        "name":"compute_total","description":"Combines the sensor readings.",
        "confidence":"hypothesis","evidence":{"kind":"manual","reference":"fixture"},
        "replace_existing_comment":false})
}

#[tokio::test]
async fn editor_projects_full_paths_and_native_call_links() {
    let f = Fixture::start().await;
    check_search(&f).await;
    check_links(&f).await;
    f.db.close().await;
}

async fn check_search(f: &Fixture) {
    let list = f
        .get(&format!(
            "{PROJECT}/functions?program=%2FBoot%2Fprogram.bin&q=sum&offset=100"
        ))
        .await;
    assert_eq!(list["functions"].as_array().unwrap().len(), 100);
    assert_eq!(list["functions"][0]["address"], "ram:00000010");
    assert_eq!(list["next_offset"], 200);
    assert_eq!(list["file_id"], "first");
    assert_eq!(list["session_generation"], "s1");
}

#[tokio::test]
async fn editor_rejects_replaced_program_and_interior_address() {
    let f = Fixture::start().await;
    for value in [
        "ram:11&file_id=first",
        "rom:10&file_id=first",
        "ram:10&file_id=replaced",
    ] {
        let path = format!("{PROJECT}/function?program=%2FBoot%2Fprogram.bin&address={value}");
        let response = f.req(reqwest::Method::GET, &path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }
    let path =
        format!("{PROJECT}/function?program=%2FBoot%2Fprogram.bin&address=ram:0x10&file_id=first");
    assert_eq!(f.get(&path).await["name"], "sum");
    f.db.close().await;
}

async fn check_links(f: &Fixture) {
    let code = f.get(&format!("{PROJECT}/function{TARGET}")).await;
    check_fallback(f, &code).await;
    assert_eq!(code["calls"][0]["program"], "/Library/program.bin");
    assert!(code["calls"][0]["address"].is_null());
    assert_eq!(code["callers"][0]["kind"], "internal");
    let comment = f.get(&format!("{PROJECT}/function/comments{TARGET}")).await;
    assert_eq!(comment["pre"], " prior\nline");
    assert_eq!(comment["address"], "ram:00000010");
    let note = f
        .get(&format!("{PROJECT}/function/annotation{TARGET}"))
        .await;
    assert_eq!(note, evidence());
}

async fn check_fallback(f: &Fixture, code: &Value) {
    let fallback = f
        .get(&format!(
            "{PROJECT}/function{TARGET}&metadata=true&file_id=first"
        ))
        .await;
    assert_eq!(fallback["signature"], code["signature"]);
    assert_eq!(fallback["session_generation"], "s1");
    assert_eq!(fallback["file_id"], "first");
}

#[tokio::test]
async fn editor_forwards_the_observed_revision_and_preserves_autosave() {
    let f = Fixture::start_with_gateway().await;
    for (action, mut body) in writes() {
        body["program"] = json!(PROGRAM);
        body["session_generation"] = json!("s1");
        let result = f
            .mutate(
                reqwest::Method::POST,
                &format!("{PROJECT}/function/{action}"),
                body,
                StatusCode::OK,
            )
            .await;
        assert_eq!(result["autosave"]["queued"], true);
    }
    f.db.close().await;
}

fn writes() -> [(&'static str, Value); 3] {
    [
        (
            "comments",
            json!({"file_id":"first","address":"ram:00000010","type":"pre",
            "previous":" prior\nline","comment":""}),
        ),
        ("annotation", annotation()),
        (
            "rename-at",
            json!({"file_id":"first","address":"ram:00000010",
            "old_name":"sum","new_name":"compute_total"}),
        ),
    ]
}

#[tokio::test]
async fn editor_refuses_ambiguous_targets_before_dispatch() {
    let f = Fixture::start_with_gateway().await;
    reject_invalid(&f).await;
    reject_legacy_rename(&f).await;
    let calls = f.provider.calls.lock().await;
    assert!(calls.iter().all(|(name, _)| name != "annotate_function"));
    assert!(calls.iter().all(|(name, _)| name != "rename_function"));
    f.db.close().await;
}

async fn reject_legacy_rename(f: &Fixture) {
    let path = format!("{PROJECT}/function/rename");
    let payload = json!({"program":PROGRAM,"old_name":"sum","new_name":"renamed"});
    let response = f
        .req(reqwest::Method::POST, &path)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert!(matches!(
        response.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ));
}

async fn reject_invalid(f: &Fixture) {
    let url = format!("{PROJECT}/function/annotation");
    for (name, value) in [
        ("address", "function"),
        ("address", "ram:xyz"),
        ("program", "name"),
        ("program", "/folder/../name"),
        ("revision", ""),
        ("file_id", ""),
        ("session_generation", ""),
    ] {
        let mut body = annotation();
        body["program"] = json!(PROGRAM);
        body["session_generation"] = json!("s1");
        body[name] = json!(value);
        reject(f, &url, body).await;
    }
}

async fn reject(f: &Fixture, url: &str, body: Value) {
    f.mutate(
        reqwest::Method::POST,
        url,
        body,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
}
