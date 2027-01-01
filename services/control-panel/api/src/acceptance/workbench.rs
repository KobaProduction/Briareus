use super::*;

const PROJECT: &str = "/analysis/projects/ghp_fixture";
const PROGRAM: &str = "/B/same.elf";

fn exact(args: &Value, mut expected: Value) -> bool {
    expected["project_id"] = json!("ghp_fixture");
    expected["program"] = json!(PROGRAM);
    *args == expected
}

pub(super) fn reply(name: &str, args: &Value) -> Option<Value> {
    let (expected, result) = match name {
        "get_current_program_info" | "list_bookmarks" => (json!({}), json!({"program":PROGRAM})),
        "list_segments" | "list_imports" | "list_exports" | "list_globals" => {
            (json!({"offset":10,"limit":100}), json!({"rows":[]}))
        }
        "save_program" if args["session_generation"] == "old" || args["file_id"] == "old" => {
            return Some(
                json!({"success":true,"session_generation":"confirmed","file_id":"f1","path":PROGRAM}),
            );
        }
        "save_program" => (
            json!({"session_generation":"confirmed","file_id":"f1"}),
            json!({"queued":true,"session_generation":"confirmed","delay_seconds":5,"file_id":"f1","path":PROGRAM}),
        ),
        _ => function_reply(name)?,
    };
    exact(args, expected).then_some(result)
}

fn function_reply(name: &str) -> Option<(Value, Value)> {
    let mut args = json!({"address":"mem:0000"});
    let result = match name {
        "get_function_by_address" => json!({"signature":"void f(void)"}),
        "get_function_variables" => {
            args["limit"] = json!(200);
            json!({"locals":[]})
        }
        "decompile_function" => json!({"decompiled":"void f(void) {}"}),
        _ => return None,
    };
    Some((args, result))
}

const VIEWS: &[&str] = &[
    "metadata",
    "bookmarks",
    "regions",
    "functions",
    "imports",
    "exports",
    "globals",
];

#[tokio::test]
async fn ghidra_workbench_reads_native_program_and_function_shapes() {
    let f = Fixture::start().await;
    for &view in VIEWS {
        let result = read(&f, view).await;
        if view == "functions" {
            assert_eq!(result["functions"][0]["address"], "mem:000a");
        }
    }
    assert_eq!(read(&f, "signature").await["signature"], "void f(void)");
    assert_eq!(read(&f, "variables").await["locals"], json!([]));
    assert_eq!(
        read(&f, "pseudocode").await["decompiled"],
        "void f(void) {}"
    );
    f.db.close().await;
}

async fn read(f: &Fixture, view: &str) -> Value {
    f.get(&format!(
        "{PROJECT}/program?program=%2FB%2Fsame.elf&view={view}&offset=10&function=mem%3A0000"
    ))
    .await
}

pub(super) fn write_reply(name: &str, args: &Value) -> Option<Value> {
    let mut expected = match name {
        "create_label" => json!({"address":"mem:0000","name":"label"}),
        "set_function_prototype" => {
            json!({"function_address":"mem:0000","prototype":"void f(void)","expected_prototype":"int f(void)"})
        }
        "set_variable_type" => {
            json!({"function_address":"mem:0000","variable_name":"v","new_type":"int","expected_type":"unsigned short"})
        }
        "rename_variables" => return rename_result(args),
        _ => return None,
    };
    expected["file_id"] = json!("f1");
    expected["session_generation"] = json!("confirmed");
    exact(args, expected).then(|| json!({"status":"success"}))
}

fn rename_result(args: &Value) -> Option<Value> {
    let source = args["variable_renames"].as_object()?.keys().next()?;
    let expected = json!({"function_address":"mem:0000","file_id":"f1","session_generation":"confirmed","variable_renames":{(source):"new"}});
    if !exact(args, expected) {
        return None;
    }
    let (method, count, failed) = match source.as_str() {
        "v" => ("batch", 1, 0),
        "retry" => ("individual", 1, 0),
        "missing" => ("batch", 0, 0),
        "failed" => ("individual", 1, 1),
        _ => return None,
    };
    Some(
        json!({"success":true,"method":method,"variables_renamed":count,"variables_failed":failed}),
    )
}

#[tokio::test]
async fn ghidra_workbench_writes_native_parameters_and_releases_without_dictionary() {
    let f = Fixture::start_with_gateway().await;
    write(&f, "label", json!({"address":"mem:0000","name":"label"})).await;
    for (path, body) in write_cases() {
        write(&f, path, body).await;
    }
    check_save_and_release(&f).await;
    f.db.close().await;
}

async fn write(f: &Fixture, path: &str, mut payload: Value) -> Value {
    payload["program"] = json!(PROGRAM);
    payload["file_id"] = json!("f1");
    payload["session_generation"] = json!("confirmed");
    f.mutate(
        reqwest::Method::POST,
        &format!("{PROJECT}/program/{path}"),
        payload,
        StatusCode::OK,
    )
    .await
}

async fn check_save_and_release(f: &Fixture) {
    assert_eq!(write(f, "save", json!({})).await["queued"], true);
    let status = f.get(&format!("{PROJECT}/save-status")).await;
    assert_eq!(status["session_generation"], "confirmed");
    f.mutate(
        reqwest::Method::POST,
        &format!("{PROJECT}/release"),
        json!({"session_generation":status["session_generation"]}),
        StatusCode::OK,
    )
    .await;
    let calls = f.provider.calls.lock().await;
    assert!(
        calls
            .iter()
            .any(|(name, args)| name == "private_commands/release-session"
                && args == &json!({"project_id":"ghp_fixture","close_project":true,"session_generation":"confirmed"}))
    );
    assert!(calls.iter().all(|(name, _)| name != "diagnostics"));
}

#[tokio::test]
async fn variable_rename_requires_a_single_confirmed_change_even_on_fallback() {
    let f = Fixture::start_with_gateway().await;
    let path = "function/variable/rename";
    let args = json!({"address":"mem:0000","old_name":"retry","new_name":"new"});
    assert_eq!(write(&f, path, args).await["method"], "individual");
    for old in ["missing", "failed"] {
        let body = json!({"address":"mem:0000","program":PROGRAM,"file_id":"f1","session_generation":"confirmed","old_name":old,"new_name":"new"});
        let url = format!("{PROJECT}/program/{path}");
        f.mutate(reqwest::Method::POST, &url, body, StatusCode::CONFLICT)
            .await;
    }
    f.db.close().await;
}

#[tokio::test]
async fn editor_symbol_mutations_require_file_identity() {
    let f = Fixture::start_with_gateway().await;
    let label = ("label", json!({"address":"mem:0000","name":"label"}));
    for (path, mut body) in write_cases().into_iter().chain([label]) {
        body["program"] = json!(PROGRAM);
        body["session_generation"] = json!("confirmed");
        let url = format!("{PROJECT}/program/{path}");
        f.mutate(
            reqwest::Method::POST,
            &url,
            body,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    f.db.close().await;
}

#[tokio::test]
async fn mismatched_save_receipts_are_conflicts() {
    let f = Fixture::start_with_gateway().await;
    let url = format!("{PROJECT}/program/save");
    for field in ["session_generation", "file_id"] {
        let mut body = json!({"program":PROGRAM,"file_id":"f1","session_generation":"confirmed"});
        body[field] = json!("old");
        f.mutate(reqwest::Method::POST, &url, body, StatusCode::CONFLICT)
            .await;
    }
    f.db.close().await;
}

#[tokio::test]
async fn stale_or_unqualified_edits_cannot_be_confirmed() {
    let f = Fixture::start_with_gateway().await;
    reject_unqualified_save(&f).await;
    reject_blind_updates(&f).await;
    let calls = f.provider.calls.lock().await;
    assert!(calls.iter().all(|(name, _)| !matches!(
        name.as_str(),
        "save_program" | "set_function_prototype" | "set_variable_type"
    )));
    f.db.close().await;
}

async fn reject_unqualified_save(f: &Fixture) {
    let url = format!("{PROJECT}/program/save");
    for body in [
        json!({"program":PROGRAM,"file_id":"f1"}),
        json!({"program":PROGRAM,"session_generation":"confirmed"}),
        json!({"program":"same.elf","session_generation":"confirmed","file_id":"f1"}),
    ] {
        f.mutate(
            reqwest::Method::POST,
            &url,
            body,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
}

async fn reject_blind_updates(f: &Fixture) {
    for (path, mut body) in write_cases().into_iter().take(2) {
        body["file_id"] = json!("f1");
        body["session_generation"] = json!("confirmed");
        body["program"] = json!(PROGRAM);
        let field = if path.ends_with("prototype") {
            "expected_prototype"
        } else {
            "expected_type"
        };
        body.as_object_mut().unwrap().remove(field);
        let url = format!("{PROJECT}/program/{path}");
        let invalid = StatusCode::UNPROCESSABLE_ENTITY;
        f.mutate(reqwest::Method::POST, &url, body, invalid).await;
    }
}

fn write_cases() -> [(&'static str, Value); 3] {
    [
        (
            "function/prototype",
            json!({"address":"mem:0000","prototype":"void f(void)","expected_prototype":"int f(void)"}),
        ),
        (
            "function/variable",
            json!({"address":"mem:0000","variable_name":"v","new_type":"int","expected_type":"unsigned short"}),
        ),
        (
            "function/variable/rename",
            json!({"address":"mem:0000","old_name":"v","new_name":"new"}),
        ),
    ]
}
