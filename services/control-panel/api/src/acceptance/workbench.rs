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
        "save_program" => (
            json!({}),
            json!({"queued":true,"session_generation":"confirmed","delay_seconds":5}),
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
    let expected = match name {
        "create_label" => json!({"address":"mem:0000","name":"label"}),
        "rename_function" => json!({"old_name":"mem:0000","new_name":"new"}),
        "set_function_prototype" => {
            json!({"function_address":"mem:0000","prototype":"void f(void)"})
        }
        "set_variable_type" => {
            json!({"function_address":"mem:0000","variable_name":"v","new_type":"int"})
        }
        "rename_variables" => json!({"function_address":"mem:0000","variable_renames":{"v":"new"}}),
        _ => return None,
    };
    exact(args, expected).then(|| json!({"success":true}))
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
        json!({}),
        StatusCode::OK,
    )
    .await;
    let calls = f.provider.calls.lock().await;
    assert!(
        calls
            .iter()
            .any(|(name, args)| name == "release_project_session"
                && args == &json!({"project_id":"ghp_fixture","close_project":true}))
    );
    assert!(calls.iter().all(|(name, _)| name != "diagnostics"));
}

fn write_cases() -> [(&'static str, Value); 4] {
    [
        (
            "function/rename",
            json!({"old_name":"mem:0000","new_name":"new"}),
        ),
        (
            "function/prototype",
            json!({"address":"mem:0000","prototype":"void f(void)"}),
        ),
        (
            "function/variable",
            json!({"address":"mem:0000","variable_name":"v","new_type":"int"}),
        ),
        (
            "function/variable/rename",
            json!({"address":"mem:0000","old_name":"v","new_name":"new"}),
        ),
    ]
}
