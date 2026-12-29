use super::*;

/// Read/write the Server's authoritative owner policy through its protected
/// admin route, never through the Panel cache or legacy settings table.
fn server_owner_policy_request(
    http: &Client,
    method: reqwest::Method,
    url: &str,
) -> reqwest::RequestBuilder {
    http.request(method, url)
        .header(reqwest::header::HOST, "server-mcp-hand:8000")
        .bearer_auth("fixture-token")
}

async fn server_owner_policy_revision(http: &Client, url: &str) -> i64 {
    let policy: Value = server_owner_policy_request(http, reqwest::Method::GET, url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    policy["revision"].as_i64().unwrap()
}

fn assert_server_policy_limit_response(response: &Value, revision: i64, seconds: u64) {
    assert_eq!(response["revision"].as_i64(), Some(revision + 1));
    assert_eq!(
        response["policy"]["max_exec_timeout_seconds"].as_u64(),
        Some(seconds)
    );
}

async fn set_server_owner_exec_limit(origin: &str, seconds: u64) {
    let client = Client::builder().no_proxy().build().unwrap();
    let url = format!("{origin}/internal/server/terminal-policy");
    let revision = server_owner_policy_revision(&client, &url).await;
    let payload = json!({"revision":revision,"policy":{
        "max_concurrent_processes":1,
        "max_exec_timeout_seconds":seconds,
        "max_job_runtime_seconds":30
    }});
    let updated = server_owner_policy_request(&client, reqwest::Method::PUT, &url)
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let next: Value = updated.json().await.unwrap();
    assert_server_policy_limit_response(&next, revision, seconds);
}

fn isolated_server_fixture_origin() -> String {
    let origin = std::env::var("BRIAREUS_TEST_SERVER_FIXTURE_ORIGIN")
        .expect("isolated Server fixture required");
    let parsed = url::Url::parse(&origin).unwrap();
    assert_eq!(parsed.scheme(), "http");
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert!(
        parsed.port().is_some()
            && parsed.path() == "/"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none()
    );
    origin
}

async fn assert_disposable_server_discovery(origin: &str) {
    let probe: Value = Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{origin}/health/discovery"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe["environment"], "fixture");
    assert_eq!(probe["service"]["id"], "server");
}

async fn assert_server_workspace_present(f: &Fixture, id: &str, expected_present: bool) {
    let overview = f.get("/terminal").await;
    let present = overview["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .any(|workspace| workspace["workspace_id"] == id);
    assert_eq!(present, expected_present);
}

async fn assert_authoritative_server_exec_limit(f: &Fixture, id: &str) {
    let result = f
        .admin
        .hands
        .call(
            "server",
            "terminal_exec",
            json!({
                "workspace_id":id,"command":"true","timeout_seconds":100
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        result["timeout_seconds"].as_f64(),
        Some(6.0),
        "Server must use the authoritative Server-owned PostgreSQL policy"
    );
}

async fn verify_server_policy_execution(f: &Fixture, origin: &str, id: &str) {
    set_server_owner_exec_limit(origin, 6).await;
    assert_server_workspace_present(f, id, false).await;
    f.admin
        .hands
        .call("server", "workspace_create", json!({"workspace_id":id}))
        .await
        .unwrap();
    assert_authoritative_server_exec_limit(f, id).await;
    set_server_owner_exec_limit(origin, 10).await;
    assert_server_workspace_present(f, id, true).await;
}

async fn start_server_panel_job(f: &Fixture, id: &str) -> String {
    let job = f
        .admin
        .hands
        .call(
            "server",
            "job_start",
            json!({
                "workspace_id":id,"command":"printf panel-wire-ok; sleep 20","timeout_seconds":30
            }),
        )
        .await
        .unwrap();
    job["job_id"].as_str().unwrap().to_owned()
}

async fn assert_server_panel_job_tail(f: &Fixture, job_id: &str) {
    let path = format!("/terminal/jobs/{job_id}");
    for _ in 0..20 {
        let response = f.get(&path).await;
        assert_eq!(response["job"]["job_id"], job_id);
        if response["tail"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("panel-wire-ok")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("expected output of the real Server job was not observed");
}

async fn assert_server_cancelled_job(f: &Fixture, path: &str) {
    let response = f
        .mutate(
            reqwest::Method::POST,
            &format!("{path}/cancel"),
            json!({}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(response["state"], "cancelled");
}

async fn assert_server_job_cleanup(f: &Fixture, path: &str) {
    assert_eq!(
        f.mutate(reqwest::Method::DELETE, path, json!({}), StatusCode::OK)
            .await["deleted"],
        true
    );
    assert_eq!(
        f.mutate(
            reqwest::Method::POST,
            "/terminal/jobs/cleanup?older_than_hours=168",
            json!({}),
            StatusCode::OK
        )
        .await["dry_run"],
        false
    );
}

async fn cancel_and_delete_server_panel_job(f: &Fixture, job_id: &str) {
    let path = format!("/terminal/jobs/{job_id}");
    assert_server_cancelled_job(f, &path).await;
    assert_server_job_cleanup(f, &path).await;
}

async fn delete_server_panel_workspace(f: &Fixture, id: &str) {
    assert_eq!(
        f.mutate(
            reqwest::Method::DELETE,
            &format!("/terminal/workspaces/{id}"),
            json!({}),
            StatusCode::OK
        )
        .await["deleted"],
        true
    );
    assert_server_workspace_present(f, id, false).await;
}

pub(super) async fn run() {
    let origin = isolated_server_fixture_origin();
    assert_disposable_server_discovery(&origin).await;
    let fixture = Fixture::start_at(Some(&format!("{origin}/mcp"))).await;
    let workspace_id = "panel-admin-contract";
    verify_server_policy_execution(&fixture, &origin, workspace_id).await;
    let job_id = start_server_panel_job(&fixture, workspace_id).await;
    assert_server_panel_job_tail(&fixture, &job_id).await;
    cancel_and_delete_server_panel_job(&fixture, &job_id).await;
    delete_server_panel_workspace(&fixture, workspace_id).await;
    fixture.db.close().await;
}
