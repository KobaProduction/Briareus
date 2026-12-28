use super::{
    audit::AuditTap,
    detail::{DetailStore, ResponseCapture},
    detail_projection,
    journal::AuditJournal,
    result_stream::WireMode,
};
use axum::{body::Bytes, http::Method};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
const POLICY: &str = r#"{"node":"fixture-node","service":"fixture","tools":["list_fixture"]}"#;
const REQUEST: &str = r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"list_fixture","arguments":{"limit":5,"secret":"never-retain","unexpected-customer-name":123}}}"#;
const ANSWER: &str = r#"{"jsonrpc":"2.0","id":9,"result":{"isError":false,"content":[{"type":"text","text":"never-retain"}],"structuredContent":{"result":{"count":3,"private":"never-retain"}}}}"#;

fn assert_filtered(detail: &Value) {
    assert_eq!(detail.pointer("/request/state"), Some(&json!("recorded")));
    assert_eq!(detail.pointer("/request/filtered"), Some(&json!(true)));
    assert_eq!(
        detail.pointer("/request/value/params/arguments"),
        Some(&json!({"limit":5}))
    );
    assert_eq!(
        detail.pointer("/response/value/result/structuredContent/result"),
        Some(&json!({"count":3}))
    );
    assert_eq!(
        detail.pointer("/response/value/result/content"),
        Some(&json!([{"type":"text"}]))
    );
    assert!(!detail.to_string().contains("never-retain"));
    assert!(!detail.to_string().contains("unexpected-customer-name"));
}

async fn inspect_tap(store: &DetailStore, id: u64) {
    let mut tap = AuditTap::new(Default::default(), "fixture".into());
    tap.bind_details(store.bind("fixture", id));
    let shared = tap.observer();
    {
        let mut probe = shared.lock().unwrap();
        probe.request_chunk(REQUEST.as_bytes());
        probe.request_complete();
    }
    tap.response(200, Some("application/json"), false);
    tap.observe(&Ok(Bytes::from_static(ANSWER.as_bytes())))
        .await;
    tap.completed();
    assert!(tap.snapshot().await.is_some());
}

#[tokio::test]
async fn detail_bounded_projection_observer_matches_wire() {
    let store = DetailStore::configure("fixture-node", Some(POLICY)).unwrap();
    inspect_tap(&store, 0).await;
    assert_filtered(&store.lookup(0));
}

#[tokio::test]
async fn detail_selection_does_not_default_to_every_tool() {
    let store = DetailStore::configure("fixture-node", Some(POLICY)).unwrap();
    assert!(DetailStore::default().bind("fixture", 1).is_none());
    assert!(DetailStore::configure("foreign-node", Some(POLICY)).is_err());
    assert!(store.bind("other", 1).is_none());
    let binding = store.bind("fixture", 1).unwrap();
    assert!(!binding.request("unapproved_tool", &json!({})));
    assert_eq!(store.lookup(1)["request"]["state"], "not_recorded");
    assert!(DetailStore::configure("fixture-node", Some("{}")).is_err());
    assert!(
        DetailStore::configure(
            "fixture-node",
            Some(r#"{"node":"fixture-node","service":"*","tools":["*"]}"#)
        )
        .is_err()
    );
}

fn response_capture(store: &DetailStore, id: u64) -> ResponseCapture {
    let binding = store.bind("fixture", id).unwrap();
    binding.request("list_fixture", &serde_json::from_str(REQUEST).unwrap());
    ResponseCapture::new(WireMode::Json, json!(9), binding)
}

#[tokio::test]
async fn detail_untrusted_and_oversized_results_never_become_recorded() {
    let store = DetailStore::configure("fixture-node", Some(POLICY)).unwrap();
    let mut invalid = response_capture(&store, 1);
    invalid.chunk(br#"{"jsonrpc":"2.0","id":99,"result":{"isError":true}}"#);
    invalid.finish();
    assert_eq!(store.lookup(1)["response"]["state"], "omitted");
    let mut too_big = response_capture(&store, 2);
    too_big.chunk(&vec![b'x'; 16385]);
    too_big.chunk(ANSWER.as_bytes());
    too_big.finish();
    assert_eq!(store.lookup(2)["response"]["state"], "omitted");
}

#[test]
fn detail_sse_response_matches_single_matching_id() {
    let events = format!(
        "data: {{\"jsonrpc\":\"2.0\",\"method\":\"notification\"}}\r\n\r\ndata: {ANSWER}\r\n\r\n"
    );
    assert_eq!(
        detail_projection::from_sse(events.as_bytes(), &json!(9)),
        detail_projection::from_json(ANSWER.as_bytes(), &json!(9))
    );
    assert!(detail_projection::from_sse(events.repeat(2).as_bytes(), &json!(9)).is_none());
}

fn custom_request(store: &DetailStore) -> AuditTap {
    let mut tap = AuditTap::new(Default::default(), "arbitrary".into());
    tap.bind_details(store.bind("arbitrary", 8));
    let req = json!({"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":"custom","arguments":{"path":"/tmp/test","accessToken":"sensitive"}}});
    let shared = tap.observer();
    {
        let mut observer = shared.lock().unwrap();
        observer.request_chunk(&serde_json::to_vec(&req).unwrap());
        observer.request_complete();
    }
    let pending = store.lookup(8);
    assert_eq!(
        pending["request"]["value"]["params"]["arguments"]["path"],
        "/tmp/test"
    );
    assert_eq!(pending["response"]["state"], "omitted");
    tap
}
async fn custom_response(tap: &mut AuditTap) {
    let response = json!({"jsonrpc":"2.0","id":"a","result":{"content":[{"type":"text","text":"z".repeat(90000)},{"type":"text","text":"{\"password\":\"sensitive\"}"}],"structuredContent":{"custom":[1,2],"token":"sensitive"}}});
    let data = format!(
        "data: {{\"jsonrpc\":\"2.0\",\"method\":\"progress\"}}\r\n\r\ndata: {response}\r\n\r\n"
    );
    tap.response(200, Some("text/event-stream"), false);
    for chunk in data.as_bytes().chunks(3000) {
        tap.observe(&Ok(Bytes::copy_from_slice(chunk))).await;
    }
    tap.completed();
    tap.snapshot().await.unwrap();
}
#[tokio::test]
async fn history_preserves_unknown_hand_payload_and_masks_credentials() {
    let store = DetailStore::configure("fixture-node", Some("history")).unwrap();

    let mut tap = custom_request(&store);
    custom_response(&mut tap).await;
    let view = store.lookup(8);
    assert_eq!(
        view["response"]["value"]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .len(),
        90000
    );
    assert_eq!(
        view["response"]["value"]["result"]["structuredContent"]["custom"],
        json!([1, 2])
    );
    assert!(!view.to_string().contains("sensitive"));
}
#[test]
fn history_masks_error_credentials() {
    let error = json!({"jsonrpc":"2.0","id":"a","error":{"code":-32000,"message":"failed","data":{"auth":"sensitive"}}});
    let output =
        super::history_json::response(error.to_string().as_bytes(), &json!("a"), false).unwrap();
    assert_eq!(output["error"]["message"], "failed");
    assert!(!output.to_string().contains("sensitive"));
}

fn owner(sub: &str) -> briareus_oidc_verifier_rs::VerifiedPrincipal {
    briareus_oidc_verifier_rs::VerifiedPrincipal {
        subject: sub.into(),
        client_id: "agent-test".into(),
        username: "fixture".into(),
        display_name: "Fixture".into(),
        roles: vec![],
        scopes: vec![],
        expires_at: u64::MAX,
    }
}

struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(std::env::temp_dir().join(format!(
            "briareus-detail-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn assert_journal_owner(j: &AuditJournal, id: u64) {
    assert!(j.has_tool(id).await.unwrap());
    assert!(!j.has_tool(id + 1).await.unwrap());
}

#[tokio::test]
async fn detail_journal_matches_exact_identified_offset() {
    let dir = Temp::new();
    let j = AuditJournal::open(&dir.0, 65536).unwrap();
    let ticket = j
        .begin("fixture", &owner("owner"), &Method::POST)
        .await
        .unwrap();
    let id = ticket.id();
    assert_eq!(id, 0);
    assert!(!j.has_tool(id).await.unwrap());
    j.identify(id, "list_fixture".into()).await.unwrap();
    assert_journal_owner(&j, id).await;
    ticket.complete(200, None).await.unwrap();
    drop(j);
    let reopened = AuditJournal::open(&dir.0, 65536).unwrap();
    assert_journal_owner(&reopened, id).await;
    assert_unrecorded(id);
}

fn assert_unrecorded(id: u64) {
    assert_eq!(
        DetailStore::default().lookup(id)["request"]["state"],
        "not_recorded"
    );
}

async fn fixture_hand(body: axum::body::Bytes) -> impl axum::response::IntoResponse {
    assert_eq!(body.as_ref(), REQUEST.as_bytes());
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        ANSWER,
    )
}

async fn hand_endpoint() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/mcp", axum::routing::post(fixture_hand));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

fn relay_owner(subject: &str) -> briareus_oidc_verifier_rs::VerifiedPrincipal {
    let mut principal = owner(subject);
    principal.expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 60;
    principal
}

async fn invoke_hand(gateway: &super::McpGateway, url: String, subject: &str) {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
    };
    let service =
        briareus_service_discovery_rs::ServiceIdentity::new("fixture", "Fixture", "svc").unwrap();
    let request = Request::post("/svc/fixture/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(REQUEST))
        .unwrap();
    let response = gateway
        .handle(service, url, &relay_owner(subject), request)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(bytes.as_ref(), ANSWER.as_bytes());
}

mod traces;

async fn verify_live_views(gateway: &super::McpGateway) {
    let detail = gateway.audit_detail(0).await.unwrap().unwrap();
    assert_filtered(&detail);
    let summary = gateway.audit_recent(None, 2).await.unwrap();
    let records = summary["records"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    let second = records[0]["id"].as_u64().unwrap();
    assert_ne!(second, 0);
    assert_filtered(&gateway.audit_detail(second).await.unwrap().unwrap());
    assert!(!summary.to_string().contains("structuredContent"));
    assert_eq!(summary["records"][0]["tool"], "list_fixture");
}

#[tokio::test]
async fn detail_real_relay_preserves_calls_by_two_actors_on_one_node() {
    let dir = Temp::new();
    let gateway = super::McpGateway::new(&dir.0, 65536)
        .unwrap()
        .with_details("fixture-node", Some(POLICY))
        .unwrap();
    let (url, task) = hand_endpoint().await;
    invoke_hand(&gateway, url.clone(), "actor-a").await;
    invoke_hand(&gateway, url, "actor-b").await;
    verify_live_views(&gateway).await;
    task.abort();
}

#[tokio::test]
async fn detail_node_scope_opts_in_across_services_without_raw_capture() {
    let policy = r#"{"node":"fixture-node","scope":"node"}"#;
    let store = DetailStore::configure("fixture-node", Some(policy)).unwrap();
    assert_node_capture_scope(policy);
    let first = store.bind("gateway-demo", 0).unwrap();
    let second = store.bind("other-service", 1).unwrap();
    let input = json!({"params":{"arguments":{"limit":5,"secret":"never-retain"}}});
    assert!(first.request("first_tool", &input));
    assert!(second.request("other_tool", &input));
    assert_eq!(
        store.lookup(0)["request"]["value"]["params"]["name"],
        "first_tool"
    );
    assert_eq!(
        store.lookup(1)["request"]["value"]["params"]["name"],
        "other_tool"
    );
    assert!(!store.lookup(1).to_string().contains("never-retain"));
}

fn assert_node_capture_scope(policy: &str) {
    assert!(DetailStore::configure("other-node", Some(policy)).is_err());
    let partial = r#"{"node":"fixture-node"}"#;
    assert!(DetailStore::configure("fixture-node", Some(partial)).is_err());
    let conflicted = r#"{"node":"fixture-node","scope":"node","service":"fixture"}"#;
    assert!(DetailStore::configure("fixture-node", Some(conflicted)).is_err());
}

async fn call_for(
    journal: &AuditJournal,
    mut actor: briareus_oidc_verifier_rs::VerifiedPrincipal,
    new_client: &str,
) -> u64 {
    actor.client_id = new_client.into();
    let ticket = journal
        .begin("fixture", &actor, &Method::POST)
        .await
        .unwrap();
    let id = ticket.id();
    journal.identify(id, "list_fixture".into()).await.unwrap();
    ticket.complete(200, None).await.unwrap();
    id
}

#[tokio::test]
async fn detail_actor_alias_is_stable_across_restart_and_client_rotation() {
    let dir = Temp::new();
    let first = first_record(&dir.0).await;
    let journal = AuditJournal::open(&dir.0, 65536).unwrap();
    let initial = journal.tool_actor(first).await.unwrap().unwrap();
    let next = call_for(&journal, owner("actor-a"), "rotated").await;
    let other = call_for(&journal, owner("actor-b"), "first").await;
    assert_eq!(
        journal.tool_actor(next).await.unwrap().as_ref(),
        Some(&initial)
    );
    assert_ne!(
        journal.tool_actor(other).await.unwrap().as_ref(),
        Some(&initial)
    );
    assert_safe_actor(&initial);
}

#[tokio::test]
async fn oidc_login_is_visible_only_from_private_actor_detail() {
    let dir = Temp::new();
    let journal = AuditJournal::open(&dir.0, 65536).unwrap();
    let mut principal = owner("private-subject");
    principal.username = "operator-login".into();
    let id = call_for(&journal, principal, "test-client").await;
    let actor = journal.tool_actor(id).await.unwrap().unwrap();
    assert_eq!(actor["login"], "operator-login");
    assert!(!actor.to_string().contains("private-subject"));
    let summary = journal.tool_summary(id).await.unwrap().unwrap();
    assert_eq!(summary["tool"], "list_fixture");
    drop(journal);
    let reopened = AuditJournal::open(&dir.0, 65536).unwrap();
    assert_eq!(reopened.tool_summary(id).await.unwrap().unwrap(), summary);
    assert!(summary.get("params").is_none());
    let public = reopened.recent(None, 10).await.unwrap();
    assert!(!public.to_string().contains("operator-login"));
    assert!(!public.to_string().contains("private-subject"));
}

#[tokio::test]
async fn oidc_actor_does_not_invent_login_from_subject() {
    let dir = Temp::new();
    let journal = AuditJournal::open(&dir.0, 65536).unwrap();
    let mut fallback = owner("subject-only");
    fallback.username = "subject-only".into();
    let id = call_for(&journal, fallback, "test-client").await;
    assert!(journal.tool_actor(id).await.unwrap().unwrap()["login"].is_null());
}

async fn first_record(path: &std::path::Path) -> u64 {
    let journal = AuditJournal::open(path, 65536).unwrap();
    call_for(&journal, owner("actor-a"), "first").await
}

fn assert_safe_actor(initial: &Value) {
    assert_eq!(initial["kind"], "oidc_account");
    assert_eq!(initial["login"], "fixture");
    assert!(!initial.to_string().contains("actor-a"));
    assert_eq!(
        super::journal_actor::actor(&json!({"subject":"historical-subject"})),
        Value::Null
    );
}
