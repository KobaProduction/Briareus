use super::*;

async fn check_public_tools(client: &JavaMcpClient, batch: &str, single: &str) {
    let tools = client.session.peer().list_all_tools().await.unwrap();
    let has = |name: &str| tools.iter().any(|tool| tool.name == name);
    for name in ["project_statistics", batch, single] {
        assert!(has(name), "missing {name}");
    }
    for raw in [
        "project_function_snapshot",
        "batch_function_annotations",
        "read_function_annotations",
    ] {
        assert!(!has(raw), "private descriptor published: {raw}");
    }
}

#[tokio::test]
#[ignore = "requires both loopback endpoints and exclusive use of coverage_native_fixture"]
async fn one_owner_across_vocabularies() {
    let fixture = Fixture::connect().await;
    let native = JavaMcpClient::connect(JavaEndpoint::NativeGhidra).await;
    check_public_tools(&native, "batch_annotate_functions", "annotate_function").await;
    check_public_tools(&fixture.client, "batch_annotate_actions", "annotate_action").await;
    let path = "/Boot/module1.elf";
    let items = fixture.items(path).await;
    let simultaneous = fixture.batch(path, &items[..17]);
    concurrent_identical(&native, &fixture, simultaneous).await;
    let request = fixture.batch(path, &items[17..]);
    dropped_client(&native, &fixture, request).await;
    fixture.close(path).await;
    check_snapshots(&native, &fixture, path).await;
    native.close().await;
    fixture.client.close().await;
}

async fn check_snapshots(native: &JavaMcpClient, fixture: &Fixture, path: &str) {
    let scope = json!({"project_id":fixture.id,"paths":[path]});
    let direct = native.call("project_statistics", scope.clone()).await;
    let translated = fixture.client.call("project_statistics", scope).await;
    assert_eq!(direct["totals"]["covered"], 36);
    assert_eq!(direct["totals"], translated["totals"]);
    assert_eq!(direct["snapshot_version"], translated["snapshot_version"]);
    for key in ["path", "file_id", "version", "counts"] {
        assert_eq!(direct["modules"][0][key], translated["modules"][0][key]);
    }
}

async fn concurrent_identical(native: &JavaMcpClient, fixture: &Fixture, request: Value) {
    let (a, b) = tokio::join!(
        native.call("batch_annotate_functions", request.clone()),
        fixture
            .client
            .call("batch_annotate_actions", request.clone())
    );
    let (write, retry) = if a["save_attempted"] == true {
        (&a, &b)
    } else {
        (&b, &a)
    };
    assert_eq!(write["save_attempted"], true);
    assert_eq!(retry["save_attempted"], false);
    check_cross_rows(&request, write, "applied");
    check_cross_rows(&request, retry, "already_applied");
}

async fn dropped_client(native: &JavaMcpClient, fixture: &Fixture, request: Value) {
    let first = fixture
        .client
        .call("batch_annotate_actions", request.clone());
    // Drop the caller on timeout. Do not retain or await the first future.
    let response = tokio::time::timeout(Duration::from_millis(5), first).await;
    assert!(response.is_err());
    let retry = native
        .call("batch_annotate_functions", request.clone())
        .await;
    assert_eq!(retry["saved"], true, "{retry}");
    println!(
        "Dropped client, retry save_attempted={}",
        retry["save_attempted"]
    );
    check_cross_rows(&request, &retry, "either");
    replay_after_reopen(fixture, &request).await;
}

async fn replay_after_reopen(fixture: &Fixture, request: &Value) {
    let path = request["program"].as_str().unwrap();
    fixture.close(path).await;
    fixture.open(path).await;
    let replay = fixture
        .client
        .call("batch_annotate_actions", request.clone())
        .await;
    assert_eq!(replay["save_attempted"], false);
    check_cross_rows(request, &replay, "already_applied");
}

fn check_cross_rows(request: &Value, result: &Value, expected: &str) {
    assert_eq!(result["saved"], true);
    assert_eq!(result["request_id"], request["request_id"]);
    let inputs = request["items"].as_array().unwrap();
    let rows = result["items"].as_array().unwrap();
    assert_eq!(rows.len(), inputs.len());
    for (i, (row, input)) in rows.iter().zip(inputs).enumerate() {
        check_cross_row(i, row, input, expected);
    }
}

fn check_cross_row(i: usize, row: &Value, input: &Value, expected: &str) {
    assert_eq!(row["index"], i);
    assert_eq!(row["address"], input["address"]);
    assert_eq!(row["readback_verified"], true);
    assert_eq!(
        row["native_name"],
        format!("{}__GUESS", input["name"].as_str().unwrap())
    );
    if expected == "either" {
        assert!(row["status"] == "applied" || row["status"] == "already_applied");
    } else {
        assert_eq!(row["status"], expected);
    }
}
