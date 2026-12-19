use super::*;

const CAPACITY: &str = "/workspace-capacity";
const LEASES: &str = "/workspace-capacity/leases";

fn authorized(f: &Fixture, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
    with_origin(f, method, path, ORIGIN)
}

fn with_origin(
    f: &Fixture,
    method: reqwest::Method,
    path: &str,
    origin: &str,
) -> reqwest::RequestBuilder {
    f.http
        .request(method, format!("{}{API}{path}", f.base))
        .bearer_auth(SKILL_PANEL_TOKEN)
        .header("Origin", origin)
}

async fn assert_admission(f: &Fixture) {
    let unauthorized = f.req(reqwest::Method::GET, CAPACITY).send().await.unwrap();
    assert_eq!(unauthorized.status(), StatusCode::FORBIDDEN);
    let cross_origin = with_origin(
        f,
        reqwest::Method::PUT,
        CAPACITY,
        "https://not-panel.fixture.test",
    )
    .json(&json!({"desired_count": 10, "expected_desired_count": 2}))
    .send()
    .await
    .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);
}

async fn assert_bound_requests(f: &Fixture) {
    let bad_node = authorized(f, reqwest::Method::PUT, CAPACITY)
        .json(&json!({"desired_count":10,"expected_desired_count":2,"node_id":"foreign"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_node.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let bad_lease = authorized(f, reqwest::Method::POST, LEASES)
        .header("Idempotency-Key", uuid::Uuid::new_v4().to_string())
        .json(&json!({"project":"/projects/not-an-empty-workspace"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_lease.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

async fn reserve_with(f: &Fixture, key: Option<uuid::Uuid>) -> reqwest::Response {
    let mut request = authorized(f, reqwest::Method::POST, LEASES).json(&json!({}));
    if let Some(key) = key {
        request = request.header("Idempotency-Key", key.to_string());
    }
    request.send().await.unwrap()
}

async fn open_empty(f: &Fixture, key: uuid::Uuid) {
    let response = reserve_with(f, Some(key)).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        response.json::<Value>().await.unwrap()["lease_id"],
        key.to_string()
    );
}

async fn assert_empty_capacity(f: &Fixture) {
    let response = authorized(f, reqwest::Method::PUT, CAPACITY)
        .json(&json!({"desired_count":10,"expected_desired_count":2}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.json::<Value>().await.unwrap()["desired_count"], 10);
    let retained = uuid::Uuid::new_v4();
    open_empty(f, retained).await;
    for _ in 0..9 {
        open_empty(f, uuid::Uuid::new_v4()).await;
    }
    assert_eq!(
        reserve_with(f, Some(uuid::Uuid::new_v4())).await.status(),
        StatusCode::CONFLICT
    );
    assert_replay_is_recoverable(f, retained).await;
}

async fn assert_replay_is_recoverable(f: &Fixture, key: uuid::Uuid) {
    let response = reserve_with(f, Some(key)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let reservation: Value = response.json().await.unwrap();
    assert_eq!(reservation["capacity"]["active_count"], 10);
    assert_eq!(reservation["lease_id"], key.to_string());
    assert_eq!(
        reserve_with(f, None).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn workspace_admission_http_only_accepts_empty_node_local_requests() {
    let f = Fixture::start().await;
    let before = f.provider.calls.lock().await.len();
    assert_admission(&f).await;
    assert_bound_requests(&f).await;
    assert_empty_capacity(&f).await;
    assert_eq!(
        f.provider.calls.lock().await.len(),
        before,
        "no native calls"
    );
}
