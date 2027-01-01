use super::*;
use tokio::sync::{Barrier, Notify};

const LEFT: &str = "11111111-1111-4111-8111-111111111111";
const RIGHT: &str = "22222222-2222-4222-8222-222222222222";
const NEXT: &str = "33333333-3333-4333-8333-333333333333";

fn part(path: &str, part: u64, done: bool, next: &str) -> Value {
    json!({"started_ms":1, "observed_ms":2, "next":next, "modules":[{
        "path":path, "part":part, "final":done, "functions":100,
        "eligible":100, "unnamed":100, "entry":0, "forwarders":0,
        "semantic_named":0, "invalid_evidence":0, "evidence":[],
        "file_id":path, "version":1, "sha256":"a".repeat(64)
    }]})
}

struct Gates {
    resume: Barrier,
    partial: Notify,
}

async fn reader(gate: Arc<Gates>, barrier: Arc<Barrier>, body: Value) -> Json<Value> {
    assert_eq!(body["project_path"], "/test/fixture.gpr");
    let cursor = body["after"].as_str().unwrap();
    await_page(cursor, &gate, &barrier).await;
    Json(match cursor {
        "" => json!({"total":2,"cursors":[LEFT,RIGHT],"started_ms":1}),
        LEFT => part("/a", 0, false, NEXT),
        NEXT => part("/a", 1, true, ""),
        RIGHT => part("/b", 0, true, ""),
        _ => panic!("unexpected cursor"),
    })
}

async fn await_page(cursor: &str, gate: &Gates, barrier: &Barrier) {
    if matches!(cursor, LEFT | RIGHT) {
        barrier.wait().await;
    }
    if matches!(cursor, NEXT | RIGHT) {
        if cursor == NEXT {
            gate.partial.notify_one();
        }
        gate.resume.wait().await;
    }
}

async fn setup() -> (Fixture, Arc<Gates>) {
    let gate = Arc::new(Gates {
        resume: Barrier::new(3),
        partial: Notify::new(),
    });
    let control = gate.clone();
    let barrier = Arc::new(Barrier::new(2));
    let routes = Router::new().route(
        "/worker/statistics",
        post(move |Json(body): Json<Value>| reader(control.clone(), barrier.clone(), body)),
    );
    (Fixture::with_routes(false, routes).await, gate)
}

#[tokio::test]
async fn statistics_two_readers_report_partial_work_while_agent_owns_worker() {
    let (f, gate) = setup().await;
    let lease = f.pool.lease(&f.id).await.unwrap();
    let pending = f.read(json!({})).await;
    tokio::time::timeout(Duration::from_secs(3), gate.partial.notified())
        .await
        .unwrap();
    assert_partial(&f.read(json!({})).await, &pending);
    tokio::time::timeout(Duration::from_secs(3), gate.resume.wait())
        .await
        .unwrap();
    let result = f.settled().await;
    assert_eq!(result["task"]["processed"], 2);
    assert_eq!(result["task"]["functions_scanned"], 300);
    assert_eq!(result["totals"]["functions"], 300);
    assert!(f.requests.lock().await.is_empty());
    drop(lease);
}

fn assert_partial(state: &Value, pending: &Value) {
    assert_eq!(state["task"]["task_id"], pending["task"]["task_id"]);
    assert_eq!(state["task"]["processed"], 0);
    assert_eq!(state["task"]["functions_scanned"], 100);
    assert_eq!(state["task"]["total_modules"], 2);
    assert!(state.get("totals").is_none());
}

async fn mixed(Json(body): Json<Value>) -> Json<Value> {
    Json(match body["after"].as_str().unwrap() {
        "" => json!({"total":2, "cursors":[LEFT,RIGHT], "started_ms":1}),
        LEFT => part("/Boot/1.elf", 0, true, ""),
        RIGHT => json!({"started_ms":1, "observed_ms":2, "next":"",
            "modules":[{"path":"/Boot/0.elf","part":0,"final":true,"unavailable":"busy"}]}),
        _ => panic!("unexpected cursor"),
    })
}

#[tokio::test]
async fn statistics_only_open_module_waits_and_is_counted_once() {
    let extra = Router::new().route("/worker/statistics", post(mixed));
    let f = Fixture::with_routes(false, extra).await;
    let lease = f.pool.lease(&f.id).await.unwrap();
    let partial = f.read(json!({})).await;
    assert_eq!(partial["totals"]["functions"], 100);
    assert_eq!(partial["task"]["processed"], 1);
    assert_eq!(partial["task"]["total_modules"], 2);
    assert_eq!(partial["task"]["state"], "waiting");
    assert!(f.requests.lock().await.is_empty());
    drop(lease);
    let view = f.settled().await;
    assert_eq!(view["totals"]["functions"], 200);
    assert_eq!(view["task"]["functions_scanned"], 200);
    assert_eq!(view["task"]["processed"], 2);
    assert_eq!(*f.requests.lock().await, vec![json!(["/Boot/0.elf"])]);
}

#[tokio::test]
async fn statistics_no_fallback_to_worker_after_invalid_manifest() {
    let routes = Router::new().route(
        "/worker/statistics",
        post(|| async { Json(json!({"total":2, "cursors":[LEFT,LEFT],"started_ms":10})) }),
    );
    let f = Fixture::with_routes(false, routes).await;
    let result = f
        .http
        .post(&f.url)
        .bearer_auth("fixture")
        .json(&json!({"project_id":f.id}))
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 503);
    assert!(f.requests.lock().await.is_empty());
}
