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
            .all(|(name, _)| name == "private_project-statistics")
    );
    let args = &calls
        .iter()
        .find(|(name, _)| name == "private_project-statistics")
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
    let path = "/analysis/projects/ghp_fixture/program/open";
    check_missing_generation(&f, path).await;
    f.mutate(
        reqwest::Method::POST,
        path,
        json!({"path":"/Boot/a.elf", "session_generation":project["session"]["session_generation"]}),
        StatusCode::OK,
    )
    .await;
    check_ghidra_calls(&f).await;
}

async fn check_missing_generation(f: &Fixture, path: &str) {
    let before = f.provider.calls.lock().await.len();
    f.mutate(
        reqwest::Method::POST,
        path,
        json!({"path":"/Boot/a.elf"}),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(f.provider.calls.lock().await.len(), before);
}

async fn check_ghidra_calls(f: &Fixture) {
    let calls = f.provider.calls.lock().await;
    assert!(calls.iter().any(|(tool, _)| tool == "private_project"));
    assert!(!calls.iter().any(|(tool, _)| tool == "diagnostics"));
    assert!(calls.iter().any(
        |(tool, args)| tool == "private_native-commands/open_program"
            && args
                == &json!({
                    "project_id":"ghp_fixture","path":"/Boot/a.elf","auto_analyze":false,"session_generation":"confirmed"
                })
    ));
}

#[tokio::test]
async fn project_statistics_forwards_exact_paths_without_escaping_selected_folder() {
    let f = Fixture::start().await;
    let query = "tree=%2FBoot&exclude=%2FBoot%2Fold&paths=%2FBoot%2Fa.elf%0A%2FBoot%2Fmissing";
    let snapshot = f.get(&format!("{URL}?{query}")).await;
    assert_eq!(snapshot["incremental"], true);
    assert_eq!(snapshot["live_available"], false);
    assert_eq!(snapshot["completed_copies"]["incoming"], 4);
    check_incremental_call(&f).await;
}

async fn check_incremental_call(f: &Fixture) {
    let calls = f.provider.calls.lock().await;
    let requests: Vec<_> = calls
        .iter()
        .filter(|(name, _)| name == "private_project-statistics")
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].1,
        json!({
            "project_id":"ghp_fixture","paths":["/Boot/a.elf","/Boot/missing"],
            "tree":"/Boot","exclude_paths":["/Boot/old"],"deduplicate":false
        })
    );
}

#[tokio::test]
async fn project_statistics_rejects_ambiguous_and_unsafe_incremental_scopes() {
    let f = Fixture::start().await;
    let before = f.provider.calls.lock().await.len();
    let large: Vec<_> = (0..65).map(|i| format!("/Boot/{i}")).collect();
    for query in [
        "paths=",
        "paths=/Boot/../a",
        "paths=/Boot/a%0A/Boot/a",
        "tree=/Boot&paths=/Bootloader/a",
        "deduplicate=true&paths=/Boot/a",
        "paths=/Boot/a%0A",
        &format!("paths={}", large.join("%0A")),
    ] {
        let request = f.req(reqwest::Method::GET, &format!("{URL}?{query}"));
        let status = request.send().await.unwrap().status();
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
    }
    assert_eq!(f.provider.calls.lock().await.len(), before);
}

#[tokio::test]
async fn project_statistics_rejects_mismatched_results_from_provider() {
    let f = Fixture::start().await;
    let request = f.req(reqwest::Method::GET, &format!("{URL}?paths=/Boot/a.elf"));
    let response = request.send().await.unwrap();
    assert!(response.status().is_server_error());
}

mod live;
