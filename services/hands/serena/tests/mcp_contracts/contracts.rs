use super::*;

#[tokio::test]
async fn catalog_registry_paths_restart() {
    let mut fixture = Fixture::new(2).await;
    let client = fixture.connect().await;
    assert_fixture_catalog(&client).await;
    register(&client, "alpha", &fixture.folder("alpha")).await;
    register(&client, "beta", &fixture.folder("beta")).await;
    assert_invalid_project_registrations(&client, &fixture).await;
    assert_active_project_identity(&client, &fixture).await;
    drop(client);
    restart_fixture_hand(&mut fixture).await;
    let client = fixture.connect().await;
    assert_restored_projects(&client, &fixture).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_fixture_catalog(client: &Client) {
    let tools = client.list_all_tools().await.unwrap();
    assert!(
        !tools
            .iter()
            .any(|t| ["execute_shell_command", "activate_project"].contains(&t.name.as_ref()))
    );
    let registration = tools.iter().find(|t| t.name == "register_project").unwrap();
    let schema = serde_json::to_value(registration).unwrap();
    assert_eq!(schema["title"], "Register Project");
    assert_eq!(
        schema["outputSchema"]["required"],
        json!(["project", "state"])
    );
    assert_fixture_listing_schema(&tools);
    assert_fixture_catalog_denials(client).await;
}

fn assert_fixture_listing_schema(tools: &[rmcp::model::Tool]) {
    let listing = tools.iter().find(|t| t.name == "list_projects").unwrap();
    let schema = serde_json::to_value(listing).unwrap();
    assert_eq!(
        schema["outputSchema"]["properties"]["result"]["type"],
        "array"
    );
    assert_eq!(schema["outputSchema"]["x-fastmcp-wrap-result"], true);
    let marker_tool = tools.iter().find(|t| t.name == "marker").unwrap();
    assert_eq!(marker_tool.input_schema["required"], json!(["project_id"]));
}

async fn assert_fixture_catalog_denials(client: &Client) {
    denied(
        client,
        "execute_shell_command",
        json!({"project_id":"alpha"}),
        "unknown tool",
    )
    .await;
    denied(
        client,
        "marker",
        json!({"project_id":"alpha"}),
        "Register the Server project",
    )
    .await;
}

async fn assert_invalid_project_registrations(client: &Client, fixture: &Fixture) {
    denied(
        client,
        "register_project",
        json!({"project_id":"alias","folder":fixture.folder("alpha")}),
        "already registered",
    )
    .await;
    denied(
        client,
        "register_project",
        json!({"project_id":"escape","folder":"/"}),
        "inside Server workspace",
    )
    .await;
    assert_symlink_project_rejected(client, fixture).await;
}

async fn assert_symlink_project_rejected(client: &Client, fixture: &Fixture) {
    std::os::unix::fs::symlink("/", fixture.folder("escape")).unwrap();
    denied(
        client,
        "register_project",
        json!({"project_id":"escape","folder":fixture.folder("escape")}),
        "inside Server workspace",
    )
    .await;
}

async fn assert_active_project_identity(client: &Client, fixture: &Fixture) {
    let (a, b) = tokio::join!(marker(client, "alpha"), marker(client, "beta"));
    assert_eq!(a["marker"], "alpha");
    assert_eq!(b["marker"], "beta");
    assert_ne!(a["pid"], b["pid"]);
    assert_eq!(marker(client, "alpha").await["pid"], a["pid"]);
    denied(
        client,
        "register_project",
        json!({"project_id":"alpha","folder":fixture.folder("gamma")}),
        "Close the project's process",
    )
    .await;
    let saved: Value =
        serde_json::from_slice(&fs::read(fixture.folder("state/projects.json")).unwrap()).unwrap();
    assert_eq!(saved["projects"].as_array().unwrap().len(), 2);
}

async fn restart_fixture_hand(fixture: &mut Fixture) {
    let engine_pid = fixture.engine_process.as_ref().unwrap().id();
    fixture.stop().await;
    assert!(
        fixture
            .engine_process
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none()
    );
    fixture.start(2, &binary("serena-contract-engine")).await;
    assert_eq!(fixture.engine_process.as_ref().unwrap().id(), engine_pid);
}

async fn assert_restored_projects(client: &Client, fixture: &Fixture) {
    assert!(
        states(client)
            .await
            .as_object()
            .unwrap()
            .values()
            .all(|p| p["state"] == "stopped")
    );
    assert_eq!(marker(client, "beta").await["marker"], "beta");
    success(client, "unregister_project", json!({"project_id":"beta"})).await;
    assert!(fixture.folder("beta/marker.txt").exists());
    assert_eq!(states(client).await.as_object().unwrap().len(), 1);
}

#[tokio::test]
async fn busy_limit_eviction_no_replay() {
    let mut fixture = Fixture::new(1).await;
    let client = fixture.connect().await;
    register(&client, "alpha", &fixture.folder("alpha")).await;
    register(&client, "beta", &fixture.folder("beta")).await;
    assert_busy_releases_only_after_denials(&client, &fixture).await;
    let first = marker(&client, "alpha").await;
    assert_eq!(marker(&client, "beta").await["marker"], "beta");
    assert_eq!(states(&client).await["alpha"]["state"], "stopped");
    assert_ne!(marker(&client, "alpha").await["pid"], first["pid"]);
    assert_interrupted_call_is_not_replayed(&client, &fixture).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_busy_releases_only_after_denials(client: &Client, fixture: &Fixture) {
    let pending = success(client, "wait_for_release", json!({"project_id":"alpha"}));
    tokio::join!(pending, assert_busy_boundary(client, fixture));
}

async fn assert_busy_boundary(client: &Client, fixture: &Fixture) {
    wait_for_file(&fixture.folder("alpha/started")).await;
    assert_eq!(states(client).await["alpha"]["state"], "busy");
    denied(
        client,
        "stop_project",
        json!({"project_id":"alpha"}),
        "active operations",
    )
    .await;
    denied(
        client,
        "marker",
        json!({"project_id":"beta"}),
        "all processes are busy",
    )
    .await;
    fs::write(fixture.folder("alpha/release"), "").unwrap();
}

async fn assert_interrupted_call_is_not_replayed(client: &Client, fixture: &Fixture) {
    denied(
        client,
        "interrupt",
        json!({"project_id":"alpha"}),
        "no retry was attempted",
    )
    .await;
    assert_eq!(
        fs::read_to_string(fixture.folder("alpha/interrupt-count")).unwrap(),
        "1\n"
    );
    assert_eq!(marker(client, "alpha").await["marker"], "alpha");
    assert_eq!(
        fs::read_to_string(fixture.folder("alpha/interrupt-count")).unwrap(),
        "1\n"
    );
}

#[tokio::test]
async fn upstream_errors_and_descendant_shutdown() {
    let mut fixture = Fixture::new(2).await;
    let client = fixture.connect().await;
    register(&client, "alpha", &fixture.folder("alpha")).await;
    assert_single_edit_error_cases(&client).await;
    assert_multi_edit_case_outcomes(&client).await;
    assert_project_descendant_shutdown(&client).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_single_edit_error_cases(client: &Client) {
    for (scenario, expected) in [
        ("missing", "No matches"),
        ("ambiguous", "Expression matches"),
        ("ambiguous_current", "ValueError: Expression matches"),
        ("failure", "backend process crashed"),
    ] {
        denied(
            client,
            "replace_content",
            json!({"project_id":"alpha","scenario":scenario}),
            expected,
        )
        .await;
    }
}

async fn assert_multi_edit_case_outcomes(client: &Client) {
    for (scenario, expected) in [
        ("count_mismatch", "NO changes were applied"),
        ("failure", "writing failed"),
    ] {
        denied(
            client,
            "replace_in_files",
            json!({"project_id":"alpha","scenario":scenario}),
            expected,
        )
        .await;
    }
    assert_mock_edit_successes(client).await;
}

async fn assert_mock_edit_successes(client: &Client) {
    for name in ["replace_content", "replace_in_files"] {
        success(
            client,
            name,
            json!({"project_id":"alpha","scenario":"normal"}),
        )
        .await;
    }
}

async fn assert_project_descendant_shutdown(client: &Client) {
    let result = success(client, "spawn_descendant", json!({"project_id":"alpha"})).await;
    let pid = result.structured_content.unwrap()["pid"].as_u64().unwrap();
    assert!(running(pid));
    success(client, "stop_project", json!({"project_id":"alpha"})).await;
    timeout(Duration::from_secs(5), async {
        while running(pid) {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("language-server descendant survived project stop");
    assert_eq!(states(client).await["alpha"]["state"], "stopped");
}

#[tokio::test]
async fn unlimited_sessions_idle_reaping_and_moved_folder() {
    let mut fixture = Fixture::new(0).await;
    let client = fixture.connect().await;
    for id in ["alpha", "beta", "gamma"] {
        register(&client, id, &fixture.folder(id)).await;
    }
    assert_unlimited_sessions_active(&client).await;
    wait_for_idle_reaping(&client).await;
    assert_moved_project_stays_scoped(&client, &fixture).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_unlimited_sessions_active(client: &Client) {
    let (a, b, c) = tokio::join!(
        marker(client, "alpha"),
        marker(client, "beta"),
        marker(client, "gamma")
    );
    assert_eq!(a["marker"], "alpha");
    assert_eq!(b["marker"], "beta");
    assert_eq!(c["marker"], "gamma");
    assert!(
        states(client)
            .await
            .as_object()
            .unwrap()
            .values()
            .all(|p| p["state"] == "running")
    );
}

async fn wait_for_idle_reaping(client: &Client) {
    timeout(Duration::from_secs(36), async {
        loop {
            if states(client)
                .await
                .as_object()
                .unwrap()
                .values()
                .all(|p| p["state"] == "stopped")
            {
                break;
            }
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("idle reaper failed");
}

async fn assert_moved_project_stays_scoped(client: &Client, fixture: &Fixture) {
    fs::rename(fixture.folder("beta"), fixture.folder("moved-beta")).unwrap();
    register(client, "moved-beta", &fixture.folder("moved-beta")).await;
    assert_eq!(marker(client, "moved-beta").await["marker"], "beta");
    denied(
        client,
        "marker",
        json!({"project_id":"beta"}),
        "inside Server workspace",
    )
    .await;
}

#[tokio::test]
async fn engine_restart_refreshes_catalog_and_preserves_registry() {
    let mut fixture = Fixture::new(2).await;
    let client = fixture.connect().await;
    register(&client, "alpha", &fixture.folder("alpha")).await;
    let first = marker(&client, "alpha").await;
    restart_engine_and_check_hand(&client, &mut fixture).await;
    assert!(
        client
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|t| t.name == "marker")
    );
    assert_eq!(marker(&client, "alpha").await["marker"], "alpha");
    assert_ne!(marker(&client, "alpha").await["pid"], first["pid"]);
    drop(client);
    fixture.stop().await;
}

async fn restart_engine_and_check_hand(client: &Client, fixture: &mut Fixture) {
    let hand_pid = fixture.process.as_ref().unwrap().id();
    let engine = fixture.engine_process.take().unwrap();
    tokio::task::spawn_blocking(move || stop_owned_child(engine))
        .await
        .unwrap();
    assert!(
        client.list_all_tools().await.is_err(),
        "stale catalog survived engine loss"
    );
    assert_eq!(states(client).await["alpha"]["state"], "stopped");
    fixture
        .start_engine(2, &binary("serena-contract-engine"))
        .await;
    assert_eq!(fixture.process.as_ref().unwrap().id(), hand_pid);
}
