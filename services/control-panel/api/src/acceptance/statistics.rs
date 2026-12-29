use super::*;

const URL: &str = "/analysis/projects/ghp_fixture/statistics";

#[tokio::test]
async fn project_statistics_forwards_scope_and_retained_copy_counts() {
    let f = Fixture::start_with_gateway().await;
    let snapshot = f
        .get(&format!(
            "{URL}?tree=%2FBoot&exclude=%2FBoot%2Fold%0A%2FBoot%2Fref&deduplicate=true"
        ))
        .await;
    assert_eq!(
        snapshot["completed_copies"],
        json!({"incoming":4,"outgoing":2,"incomplete":false})
    );
    assert_eq!(snapshot["unavailable"][0]["unavailable"], "busy");
    assert_eq!(snapshot["totals"]["covered"], 4);
    assert_eq!(snapshot["modules"][0]["file_id"], "fixture-file");
    check_scope(&f).await;
}

async fn check_scope(f: &Fixture) {
    let calls = f.provider.calls.lock().await;
    assert!(
        calls
            .iter()
            .any(|(tool, args)| tool == "job_list" && args["compact"] == true)
    );
    assert!(!calls.iter().any(|(tool, _)| tool == "job_query"));
    let args = &calls
        .iter()
        .find(|(name, _)| name == "project_statistics")
        .unwrap()
        .1;
    assert_eq!(
        args,
        &json!({"project_id":"ghp_fixture","tree":"/Boot","deduplicate":true,"exclude_paths":["/Boot/old","/Boot/ref"]})
    );
}

#[tokio::test]
async fn project_statistics_blocks_invalid_scope_and_unverified_requests() {
    let f = Fixture::start_with_gateway().await;
    let before = f.provider.calls.lock().await.len();
    let request = f.req(reqwest::Method::GET, &format!("{URL}?tree=%2F..%2FBoot"));
    assert_eq!(
        request.send().await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let response = f
        .http
        .get(format!("{}{API}{URL}", f.base))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(f.provider.calls.lock().await.len(), before);
}

#[tokio::test]
async fn project_statistics_browsing_calls_ghidra_without_vocabulary_or_reanalysis() {
    let f = Fixture::start_with_gateway().await;
    let project = f.get("/analysis/projects/ghp_fixture").await;
    assert_eq!(project["programs"][0]["name"], "fixture.elf");
    f.mutate(
        reqwest::Method::POST,
        "/analysis/projects/ghp_fixture/program/open",
        json!({"path":"/Boot/a.elf"}),
        StatusCode::OK,
    )
    .await;
    check_ghidra_calls(&f).await;
}

async fn check_ghidra_calls(f: &Fixture) {
    let calls = f.provider.calls.lock().await;
    assert!(calls.iter().any(|(tool, _)| tool == "list_open_programs"));
    assert!(!calls.iter().any(|(tool, _)| tool == "diagnostics"));
    assert!(calls.iter().any(|(tool, args)| tool == "open_program"
        && args
            == &json!({
                "project_id":"ghp_fixture","path":"/Boot/a.elf","auto_analyze":false
            })));
}
