//! Integration with the disposable Ghidra Hand publisher. Run with a private
//! loopback Valkey only. No configuration is inherited from production.
use super::*;
use briareus_service_discovery_rs::DiscoveryConfig;

fn local_config() -> DiscoveryConfig {
    let port: u16 = std::env::var("GHIDRA_STATS_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let namespace = std::env::var("GHIDRA_STATS_TEST_NS").unwrap();
    assert!(namespace.starts_with("ghidra-coverage-test-"));
    DiscoveryConfig {
        enabled: true,
        valkey_url: format!("redis://127.0.0.1:{port}/0"),
        username: "default".to_owned(),
        password: std::env::var("GHIDRA_STATS_TEST_PASSWORD").unwrap(),
        namespace,
        environment: "test".into(),
    }
}

async fn socket(f: &Fixture) -> FixtureSocket {
    let mut ws = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut ws).await["type"], "ready");
    ws.send(Message::Text(
        r#"{"type":"subscribe","topics":["management.events"]}"#.into(),
    ))
    .await
    .unwrap();
    let ack = read_ws(&mut ws).await;
    assert_eq!(ack["type"], "subscribed");
    assert_eq!(ack["topics"], json!(["management.events"]));
    // Existing management snapshot when the fixture just opened a project.
    let previous = f.admin.core.events.snapshot("management.events").await;
    if previous.is_some() {
        assert_eq!(read_ws(&mut ws).await["type"], "snapshot");
    }
    ws
}

async fn receive_change(ws: &mut FixtureSocket) -> Value {
    receive_statistics(ws, None).await
}

fn auxiliary_event(event: &Value, project_id: Option<&Value>) -> bool {
    if event["type"] == "analysis.statistics.task" {
        if let Some(id) = project_id {
            assert_eq!(&event["data"]["project_id"], id);
        }
        assert!(event["data"]["task_id"].is_string());
        return true;
    }
    if let Some(id) = project_id
        && matches!(
            event["type"].as_str(),
            Some("analysis.project.contents" | "analysis.jobs.changed")
        )
    {
        assert_eq!(&event["data"]["project_id"], id);
        return true;
    }
    false
}
async fn receive_statistics(ws: &mut FixtureSocket, project_id: Option<&Value>) -> Value {
    let event = loop {
        let event = read_ws(ws).await;
        assert_eq!(event["topic"], "management.events");
        if !auxiliary_event(&event, project_id) {
            break event;
        }
    };
    assert_eq!(event["type"], "analysis.statistics.changed");
    assert_eq!(event["data"]["available"], true);
    if event["data"]["full"] == true && event["data"].get("project_id").is_none() {
        for kind in ["analysis.project.contents", "analysis.jobs.changed"] {
            let hint = read_ws(ws).await;
            assert_eq!(hint["type"], kind);
            assert_eq!(hint["data"]["full"], true);
        }
    }
    event["data"].clone()
}

#[tokio::test]
#[ignore = "requires isolated loopback Valkey and the Ghidra Hand publish_fixture"]
async fn project_statistics_from_hand_reaches_authenticated_browser() {
    let f = Fixture::start().await;
    let mut ws = socket(&f).await;
    let events = f.admin.core.events.clone();
    let sub = tokio::spawn(events.fixture_statistics_subscription(local_config()));
    verify_changes(&mut ws).await;
    assert_eq!(f.get(URL).await["live_available"], true);
    ws.send(Message::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();
    assert_eq!(read_ws(&mut ws).await["type"], "pong");
    sub.abort();
}

async fn verify_changes(ws: &mut FixtureSocket) {
    let attach = receive_change(ws).await;
    assert_eq!(attach, json!({"available":true,"full":true,"paths":[]}));
    println!("Statistics subscriber ready");
    let first = receive_change(ws).await;
    assert_eq!(first, attach);
    let next = receive_change(ws).await;
    assert_eq!(
        next,
        json!({"available":true,"full":false,
        "project_id":"ghp_0123456789abcdef01234567","paths":["/Boot/agent.elf"]})
    );
}

use super::super::editor_live::{BOOT, MAIN, endpoint, project, release, write};

async fn live_project(f: &Fixture) -> String {
    let path = project(f).await;
    write(f, &format!("{path}/open"), json!({})).await;
    super::super::editor_live::open_boot(f, &path).await;
    path
}

async fn agent_change(f: &Fixture, project: &str) {
    let path = format!("{project}/program/function/annotation?program={BOOT}&address={MAIN}");
    let note = f.get(&path).await;
    assert_eq!(note["raw_name"], "CollectReadings");
    let args = json!({
        "project_id":project.rsplit('/').next().unwrap(),
        "session_generation":note["session_generation"],"program":BOOT, "address":MAIN, "file_id":note["file_id"], "revision":note["revision"],
        "name":"read_sensor_pair","description":"Read the sensor twice.",
        "expected_native_name":note["raw_name"],"confidence":"hypothesis",
        "evidence":{"kind":"manual","reference":"fixture"},"replace_existing_comment":false
    });
    // Bypass the panel's HTTP write route so its own management events
    // cannot satisfy this test. Only the Hand observes this mutation.
    let hands = &f.admin.hands;
    let response = hands
        .call("ghidra", "annotate_function", args)
        .await
        .unwrap();
    assert_eq!(response["readback_verified"], true);
}

fn module(snapshot: &Value) -> &Value {
    snapshot["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"] == BOOT)
        .unwrap()
}

async fn snapshot_after_event(
    f: &Fixture,
    project: &str,
    before: &Value,
    ws: &mut FixtureSocket,
) -> Value {
    // Program-open notifications can still be in the publisher's coalescing
    // window when this subscription attaches. Never poll for the new version.
    // A pending view has to be followed by another scoped WebSocket event.
    let url = format!("{project}/statistics?paths={BOOT}");
    for _ in 0..3 {
        let event = receive_statistics(ws, Some(&before["project_id"])).await;
        assert_eq!(event["project_id"], before["project_id"]);
        assert_eq!(event["full"], false);
        assert_eq!(event["paths"], json!([BOOT]));
        let delta = f.get(&url).await;
        assert_eq!(delta["incremental"], true);
        assert_eq!(delta["selected_programs"], 1);
        assert_ne!(delta["refresh_failed"], true);
        if delta["refreshing"] != true {
            return delta;
        }
    }
    panic!("No statistics completion after the module edit")
}

async fn verify_delta(f: &Fixture, project: &str, before: &Value, delta: &Value) {
    let url = format!("{project}/statistics");
    let after = f.get(&url).await;
    assert_eq!(after["incremental"], false);
    assert_eq!(module(delta)["counts"], module(&after)["counts"]);
    let native = native_totals(f, project).await;
    assert_hypothesis_advanced(before, &after, &native);
    assert_ne!(before["snapshot_version"], after["snapshot_version"]);
}

async fn native_totals(f: &Fixture, project: &str) -> Value {
    let project_id = project.rsplit('/').next().unwrap();
    f.admin
        .hands
        .call(
            "ghidra",
            "project_statistics",
            json!({"project_id":project_id}),
        )
        .await
        .unwrap()
}
fn assert_hypothesis_advanced(before: &Value, after: &Value, native: &Value) {
    assert_eq!(
        after["totals"]["hypothesis"].as_u64().unwrap(),
        before["totals"]["hypothesis"].as_u64().unwrap() + 1,
        "Expected the first ready event to expose the edit. Before {:?}, after {:?}, refreshing {:?}, failed {:?}, module {}, independent native totals {}",
        before["snapshot_version"],
        after["snapshot_version"],
        after["refreshing"],
        after["refresh_failed"],
        module(after)["counts"],
        native["totals"]
    );
    assert_eq!(
        native["totals"]["hypothesis"],
        after["totals"]["hypothesis"]
    );
}

#[tokio::test]
#[ignore = "requires a fresh disposable editor.gpr with Ghidra MCP and local Valkey"]
async fn project_statistics_live_edit_refreshes_one_module() {
    let f = Fixture::start_at(Some(&endpoint())).await;
    let project = live_project(&f).await;
    let before = f.get(&format!("{project}/statistics")).await;
    assert!(before["totals"]["programs"].as_u64().unwrap() >= 2);
    let mut ws = socket(&f).await;
    let events = f.admin.core.events.clone();
    let sub = tokio::spawn(events.fixture_statistics_subscription(local_config()));
    assert_eq!(receive_change(&mut ws).await["full"], true);
    agent_change(&f, &project).await;
    let delta = await_edit(&f, &project, &before, &mut ws).await;
    verify_delta(&f, &project, &before, &delta).await;
    sub.abort();
    release(&f, &project).await;
    f.db.close().await;
}

async fn await_edit(f: &Fixture, project: &str, before: &Value, ws: &mut FixtureSocket) -> Value {
    tokio::time::timeout(
        std::time::Duration::from_secs(8),
        snapshot_after_event(f, project, before, ws),
    )
    .await
    .expect("Missing completed Hand snapshot")
}

async fn link(listener: &tokio::net::TcpListener) -> tokio::task::JoinHandle<()> {
    let (mut front, _) = tokio::time::timeout(Duration::from_secs(8), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let port: u16 = std::env::var("GHIDRA_STATS_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let mut back = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = tokio::io::copy_bidirectional(&mut front, &mut back).await;
    })
}

#[tokio::test]
#[ignore = "requires authenticated loopback Valkey"]
async fn project_statistics_reconnect_after_subscription_loss() {
    let f = Fixture::start().await;
    let mut ws = socket(&f).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = local_config();
    config.valkey_url = format!("redis://{}/0", listener.local_addr().unwrap());
    let events = f.admin.core.events.clone();
    let sub = tokio::spawn(events.fixture_statistics_subscription(config));
    let first = link(&listener).await;
    assert_eq!(receive_change(&mut ws).await["full"], true);
    first.abort();
    let loss = read_ws(&mut ws).await;
    assert_eq!(loss["type"], "analysis.statistics.unavailable");
    assert_eq!(f.get(URL).await["live_available"], false);
    let next = link(&listener).await;
    assert_eq!(receive_change(&mut ws).await["full"], true);
    assert_eq!(f.get(URL).await["live_available"], true);
    sub.abort();
    next.abort();
}
