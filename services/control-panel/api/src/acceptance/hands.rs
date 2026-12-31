use super::*;

async fn assert_server_terminal_and_job(f: &Fixture) {
    assert_eq!(f.get("/terminal").await["status"]["uid"], 1000);
    assert_eq!(
        f.get("/terminal/jobs/fixture").await["tail"]["cursor"],
        3616
    );
}

async fn mutate_server_jobs_and_workspace(f: &Fixture) {
    for (method, path) in [
        (reqwest::Method::POST, "/terminal/jobs/fixture/cancel"),
        (reqwest::Method::DELETE, "/terminal/jobs/fixture"),
        (
            reqwest::Method::POST,
            "/terminal/jobs/cleanup?older_than_hours=168",
        ),
        (reqwest::Method::DELETE, "/terminal/workspaces/fixture"),
    ] {
        f.mutate(method, path, json!({}), StatusCode::OK).await;
    }
}

async fn verify_server_job_lifecycle(f: &Fixture) {
    assert_server_terminal_and_job(f).await;
    mutate_server_jobs_and_workspace(f).await;
}

async fn assert_and_create_analysis_project(f: &Fixture) {
    assert_eq!(
        f.get("/analysis/projects/ghp_fixture").await["programs"][0]["name"],
        "fixture.elf"
    );
    f.mutate(
        reqwest::Method::POST,
        "/analysis/projects",
        json!({"name":"Fixture"}),
        StatusCode::OK,
    )
    .await;
}

async fn close_analysis_project_lifecycle(f: &Fixture) {
    let path = "/analysis/projects/ghp_fixture";
    let release = format!("{path}/release");
    let (post, delete) = (reqwest::Method::POST, reqwest::Method::DELETE);
    let open = format!("{path}/open");
    f.mutate(post.clone(), &open, json!({}), StatusCode::OK)
        .await;
    guarded_change(f, post, &release, json!({"session_generation":"current"})).await;
    guarded_change(f, delete, path, json!({"closed_repository":"fixture"})).await;
}

async fn guarded_change(f: &Fixture, method: reqwest::Method, path: &str, body: Value) {
    f.mutate(
        method.clone(),
        path,
        json!({}),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    f.mutate(method, path, body, StatusCode::OK).await;
}

async fn verify_analysis_project_lifecycle(f: &Fixture) {
    assert_and_create_analysis_project(f).await;
    close_analysis_project_lifecycle(f).await;
}

async fn assert_analysis_worker_inventory(f: &Fixture) {
    assert_eq!(f.get("/analysis/workers").await["count"], 1);
    assert_eq!(f.get("/analysis/workers/0").await["worker_index"], 0);
    assert_eq!(f.get("/analysis/workers/0/heap").await["max_heap_mb"], 4096);
}

async fn configure_analysis_worker(f: &Fixture) {
    f.mutate(
        reqwest::Method::PUT,
        "/analysis/workers/0",
        json!({"enabled":false}),
        StatusCode::OK,
    )
    .await;
    f.mutate(
        reqwest::Method::PUT,
        "/analysis/workers/0/heap",
        json!({"max_heap_mb":4096}),
        StatusCode::OK,
    )
    .await;
}

async fn operate_analysis_worker(f: &Fixture) {
    for operation in ["hard-stop", "start", "clear-queue"] {
        f.mutate(
            reqwest::Method::POST,
            &format!("/analysis/workers/0/{operation}"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    }
}

#[tokio::test]
async fn restart_from_list_reopens_only_the_confirmed_project() {
    let f = Fixture::start_with_gateway().await;
    let path = "/analysis/workers/0/recover";
    let mut body =
        json!({"project_id":"ghp_fixture","assignment_token":"stale","reopen_project":true});
    let post = reqwest::Method::POST;
    f.mutate(post.clone(), path, body.clone(), StatusCode::CONFLICT)
        .await;
    body["assignment_token"] = json!("current");
    let result = f.mutate(post, path, body, StatusCode::OK).await;
    assert_eq!(result["reopened"], true);
    let calls = f.provider.calls.lock().await;
    let opened: Vec<_> = calls
        .iter()
        .filter(|(name, _)| name == "open_project")
        .collect();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].1, json!({"project_id":"ghp_fixture"}));
}

async fn verify_guarded_restart(f: &Fixture) {
    let path = "/analysis/workers/0/recover";
    let post = reqwest::Method::POST;
    f.mutate(
        post.clone(),
        path,
        json!({}),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    let worker = f.get("/analysis/workers/0").await;
    let mut payload = json!({"project_id":worker["project_id"],"assignment_token":"stale"});
    f.mutate(post.clone(), path, payload.clone(), StatusCode::CONFLICT)
        .await;
    payload["assignment_token"] = worker["assignment_token"].clone();
    let result = f.mutate(post, path, payload, StatusCode::OK).await;
    assert_eq!(result["restarted"], true);
}

async fn verify_analysis_worker_administration(f: &Fixture) {
    assert_analysis_worker_inventory(f).await;
    configure_analysis_worker(f).await;
    operate_analysis_worker(f).await;
    verify_guarded_restart(f).await;
}

async fn verify_analysis_coverage_reconciliation(f: &Fixture) {
    let coverage = f
        .get("/analysis/projects/ghp_fixture/coverage?program=fixture.elf")
        .await;
    assert_eq!(coverage["meta"]["status"], "pending");
    let due = f.admin.snapshots.coverage_due().await.unwrap();
    assert_eq!(due.len(), 1);
    let result = crate::snapshots::coverage(&f.admin.hands, &due[0].1)
        .await
        .unwrap();
    assert_eq!(result["sample_size"], 50);
    assert_eq!(result["total_functions"], 100);
    f.admin.snapshots.success(&due[0].0, result).await.unwrap();
    assert_eq!(
        f.get("/analysis/projects/ghp_fixture/coverage?program=fixture.elf")
            .await["coverage"]["evaluated_functions"],
        50
    );
}

async fn verify_browser_configuration(f: &Fixture) {
    assert_eq!(f.get("/browser/state").await["running"], true);
    f.mutate(
        reqwest::Method::PUT,
        "/browser/theme",
        json!({"color_scheme":"dark"}),
        StatusCode::OK,
    )
    .await;
    verify_browser_tab_limits(f).await;
}

async fn verify_browser_tab_limits(f: &Fixture) {
    for (limit, expected) in [(2, StatusCode::OK), (0, StatusCode::UNPROCESSABLE_ENTITY)] {
        f.mutate(
            reqwest::Method::PUT,
            "/browser/tabs/policy",
            json!({"max_tabs":limit,"idle_close_enabled":true,"idle_timeout_seconds":300}),
            expected,
        )
        .await;
    }
}

async fn assert_browser_remote_debug(f: &Fixture) {
    let debug = f
        .mutate(
            reqwest::Method::POST,
            "/browser/remote-debug",
            json!({"page_id":"fixture-page"}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(debug["protocol"], "briareus.v1");
    assert_eq!(
        debug["websocket_path"],
        "/api/browser/cdp/page/fixture-target"
    );
}

async fn assert_browser_control_operations(f: &Fixture) {
    for operation in ["hard-stop", "restart"] {
        f.mutate(
            reqwest::Method::POST,
            &format!("/browser/{operation}"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    }
}

async fn verify_browser_viewport_and_controls(f: &Fixture) {
    let viewport = f
        .mutate(
            reqwest::Method::PUT,
            "/browser/viewport",
            json!({"page_id":"fixture-page","width":800,"height":600}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(viewport["viewport_revision"], 1);
    assert_browser_remote_debug(f).await;
    assert_browser_control_operations(f).await;
}

async fn verify_removed_browser_routes(f: &Fixture) {
    for legacy in [
        "/browser/external/status",
        "/browser/external/connect",
        "/browser/external/disconnect",
        "/browser/external/reset",
    ] {
        assert_eq!(
            f.req(reqwest::Method::GET, legacy)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
}

async fn verify_browser_owner_outage(f: &Fixture) {
    let before = f.provider.calls.lock().await.len();
    f.active.lock().await.remove("playwright");
    assert_eq!(
        f.req(reqwest::Method::GET, "/browser/state")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(before, f.provider.calls.lock().await.len());
    f.active.lock().await.insert("playwright".into());
    assert_eq!(f.get("/browser/state").await["running"], true);
}

fn multipart_fixture_upload(content: &str) -> String {
    format!(
        "--fixture\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.txt\"\r\nContent-Type: text/plain\r\n\r\n{content}\r\n--fixture\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\nproject\r\n--fixture--\r\n"
    )
}

async fn send_fixture_upload(f: &Fixture, content: &str) -> StatusCode {
    f.req(reqwest::Method::POST, "/files/upload")
        .header("content-type", "multipart/form-data; boundary=fixture")
        .body(multipart_fixture_upload(content))
        .send()
        .await
        .unwrap()
        .status()
}

async fn verify_workspace_upload_roundtrip(f: &Fixture) {
    assert_eq!(send_fixture_upload(f, "test-content").await, StatusCode::OK);
    let listing = f.get("/files?path=project").await;
    assert_eq!(listing["listing"]["entries"][0]["name"], "fixture.txt");
    let downloaded = f
        .req(
            reqwest::Method::GET,
            "/files/download?path=project/fixture.txt",
        )
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(downloaded, "test-content");
}

async fn assert_unreadable_workspace_path(f: &Fixture, path: &str) {
    let response = f
        .req(
            reqwest::Method::GET,
            &format!("/files/download?path={path}"),
        )
        .send()
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::OK);
}

async fn verify_workspace_path_confinement(f: &Fixture) {
    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/passwd", f.root.path().join("workspace/escape")).unwrap();
    assert_unreadable_workspace_path(f, "escape").await;
    assert_unreadable_workspace_path(f, "../db.sqlite").await;
}

async fn verify_workspace_file_access(f: &Fixture) {
    verify_workspace_upload_roundtrip(f).await;
    assert_eq!(
        send_fixture_upload(f, "must-not-overwrite").await,
        StatusCode::BAD_REQUEST
    );
    verify_workspace_path_confinement(f).await;
    f.mutate(
        reqwest::Method::DELETE,
        "/files?path=project/fixture.txt",
        json!({}),
        StatusCode::OK,
    )
    .await;
}

async fn assert_gateway_realtime_snapshots(f: &Fixture, socket: &mut FixtureSocket) {
    let subscription = json!({"type":"subscribe","topics":["gateway.calls"]}).to_string();
    assert_gateway_realtime_ready(f, socket, &subscription).await;
    f.prime_gateway().await;
    assert_eq!(read_ws(socket).await["type"], "snapshot");
}

async fn send_gateway_socket_command(socket: &mut FixtureSocket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn assert_gateway_realtime_commands(socket: &mut FixtureSocket) {
    send_gateway_socket_command(socket, json!({"type":"subscribe","topic":"invalid"})).await;
    assert_eq!(read_ws(socket).await["code"], "invalid_topic");
    send_gateway_socket_command(socket, json!({"type":"ping"})).await;
    assert_eq!(read_ws(socket).await["type"], "pong");
}

async fn assert_short_lived_socket_closes(f: &Fixture) {
    let mut socket = f.ws("fixture-short").await;
    assert_eq!(read_ws(&mut socket).await["type"], "ready");
    let close = tokio::time::timeout(Duration::from_secs(4), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(close,Message::Close(Some(frame)) if u16::from(frame.code)==4401));
}

async fn verify_gateway_realtime_reconciliation(f: &Fixture) {
    let mut socket = f.ws(TOKEN).await;
    assert_gateway_realtime_snapshots(f, &mut socket).await;
    assert_gateway_realtime_commands(&mut socket).await;
    assert_short_lived_socket_closes(f).await;
}

#[tokio::test]
async fn failed_save_during_release_returns_validation_error() {
    let fixture = Fixture::start().await;
    for project in ["ghp_unsaved", "ghp_protected"] {
        fixture
            .mutate(
                reqwest::Method::POST,
                &format!("/analysis/projects/{project}/release"),
                json!({"session_generation":"current"}),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
    }
    fixture.db.close().await;
}

#[tokio::test]
async fn busy_project_release_returns_conflict_without_retry() {
    let fixture = Fixture::start().await;
    fixture
        .mutate(
            reqwest::Method::POST,
            "/analysis/projects/ghp_busy/release",
            json!({"session_generation":"current"}),
            StatusCode::CONFLICT,
        )
        .await;
    let calls = fixture.provider.calls.lock().await.clone();
    assert_eq!(
        calls
            .iter()
            .filter(|(name, _)| name == "release_project_session")
            .count(),
        1
    );
    fixture.db.close().await;
}

#[tokio::test]
async fn reverse_coverage_uses_native_pages_and_qualified_addresses() {
    let fixture = Fixture::start().await;
    let params = crate::snapshots::CoverageParameters {
        project_id: "ghp_fixture".into(),
        program: "/Boot/large".into(),
        full: false,
    };
    let report = crate::snapshots::coverage(&fixture.admin.hands, &params)
        .await
        .unwrap();
    assert_eq!(report["total_functions"], 1001);
    assert_eq!(report["evaluated_functions"], 50);
    let calls = fixture.provider.calls.lock().await.clone();
    assert_coverage_fixture_calls(&calls);
    fixture.db.close().await;
}

fn assert_coverage_fixture_calls(calls: &[(String, Value)]) {
    let mut measurements = Vec::new();
    let mut offsets = Vec::new();
    for (name, args) in calls {
        assert!(args.get("operation").is_none());
        assert!(args.get("kind").is_none());
        match name.as_str() {
            "list_functions_enhanced" => offsets.push(args["offset"].as_u64().unwrap()),
            "analyze_function_completeness" => {
                measurements.push(args["addresses"].as_str().unwrap())
            }
            "diagnostics" | "query_actions" | "query_functions" => panic!("Vocabulary dependency"),
            _ => {}
        }
    }
    assert_eq!(offsets, [0, 1000]);
    assert_eq!(measurements.len(), 3);
    assert!(measurements[0].starts_with("mem:0000,"));
    assert!(measurements[2].ends_with("mem:03e8"));
}

pub(super) async fn verify_administration() {
    let fixture = Fixture::start_with_gateway().await;
    verify_server_job_lifecycle(&fixture).await;
    verify_analysis_project_lifecycle(&fixture).await;
    verify_analysis_worker_administration(&fixture).await;
    verify_analysis_coverage_reconciliation(&fixture).await;
    verify_browser_configuration(&fixture).await;
    verify_browser_viewport_and_controls(&fixture).await;
    verify_removed_browser_routes(&fixture).await;
    verify_browser_owner_outage(&fixture).await;
    verify_workspace_file_access(&fixture).await;
    verify_gateway_realtime_reconciliation(&fixture).await;
    fixture.db.close().await;
}
