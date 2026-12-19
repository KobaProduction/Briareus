//! Metadata and CAS assertions on disposable loopback HTTP infrastructure only.
use super::{API, Fixture, ORIGIN, SKILL_PANEL_TOKEN, TOKEN};
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};
const PATH: &str = "/resource-controls/provider-chromium";

fn payload() -> Value {
    json!({"expected_revision":0,"limits":{"cpu_millicores":750,"memory_mib":1536,"pids_limit":192,"shm_mib":128}})
}

async fn send(f: &Fixture, verb: Method, path: &str, token: &str, data: Value) -> Response {
    f.http
        .request(verb, format!("{}{API}{path}", f.base))
        .bearer_auth(token)
        .header("Origin", ORIGIN)
        .json(&data)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn resource_controls_require_panel_session_and_origin() {
    let f = Fixture::start().await;
    let r = send(&f, Method::GET, PATH, TOKEN, Value::Null).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let response = f
        .http
        .put(format!("{}{API}{PATH}", f.base))
        .bearer_auth(SKILL_PANEL_TOKEN)
        .header("Origin", "https://wrong.fixture.test")
        .json(&payload())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn resource_controls_save_draft_but_do_not_mutate_container() {
    let f = Fixture::start().await;
    let r = send(&f, Method::PUT, PATH, SKILL_PANEL_TOKEN, payload()).await;
    assert_eq!(r.status(), StatusCode::OK);
    let ack: Value = r.json().await.unwrap();
    assert_eq!(ack, json!({"revision":1,"status":"saved_not_applied"}));
    assert_saved_not_observed(&f).await;
    assert_eq!(
        send(&f, Method::PUT, PATH, SKILL_PANEL_TOKEN, payload())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_apply_unavailable(&f).await;
}

async fn assert_saved_not_observed(f: &Fixture) {
    let state: Value = send(f, Method::GET, PATH, SKILL_PANEL_TOKEN, Value::Null)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(state["node"], "fixture-node");
    assert_eq!(state["saved"]["limits"], payload()["limits"]);
    assert!(state["observed"].is_null());
    assert_eq!(state["apply_available"], false);
}

async fn assert_apply_unavailable(f: &Fixture) {
    let endpoint = format!("{PATH}/apply");
    let r = send(
        f,
        Method::POST,
        &endpoint,
        SKILL_PANEL_TOKEN,
        json!({"expected_revision":1,"expected_head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}),
    )
    .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
}
