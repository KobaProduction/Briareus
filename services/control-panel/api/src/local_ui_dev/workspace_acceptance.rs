use axum::{
    body::{Body, to_bytes},
    extract::{Path as AxumPath, Query},
    http::Method,
};
use serde_json::Value;

use super::*;

const ORIGIN: &str = "http://127.0.0.1:18080";
const CAPACITY: &str = "/api/workspace-capacity";
const LEASE_ID: &str = "00000000-0000-4000-8000-000000000001";

fn authenticated(method: Method, path: &str, creds: &Credentials, body: Body) -> Request {
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("x-briareus-csrf", &creds.csrf)
        .body(body)
        .unwrap()
}

async fn checked(app: &Router, req: Request, expected: StatusCode) -> Value {
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(status, expected, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

async fn open_empty_lease(app: &Router, creds: &Credentials) {
    let mut req = authenticated(
        Method::POST,
        &format!("{CAPACITY}/leases"),
        creds,
        Body::from("{}"),
    );
    req.headers_mut()
        .insert("idempotency-key", HeaderValue::from_static(LEASE_ID));
    let created = checked(app, req, StatusCode::CREATED).await;
    assert_eq!(created["lease_id"], LEASE_ID);
    assert_eq!(created["capacity"]["active_count"], 1);
}

#[tokio::test]
async fn workspace_fixture_releases_empty_lease_through_real_api() {
    let credentials = Arc::new(Credentials::new());
    let state = tempfile::tempdir().unwrap();
    let admin = local_admin(state.path(), &credentials, ORIGIN)
        .await
        .unwrap();
    let app = local_api_routes(admin, credentials.clone(), ORIGIN.into());
    open_empty_lease(&app, &credentials).await;
    let req = authenticated(
        Method::DELETE,
        &format!("{CAPACITY}/leases/{LEASE_ID}"),
        &credentials,
        Body::empty(),
    );
    let counts = checked(&app, req, StatusCode::OK).await;
    assert_eq!(counts["active_count"], 0);
    assert_eq!(counts["available_count"], 2);
}

#[derive(Deserialize)]
struct Probe {
    mode: String,
}

async fn query_probe(AxumPath(id): AxumPath<String>, Query(q): Query<Probe>) -> Json<Value> {
    Json(json!({"id":id,"mode":q.mode}))
}

fn probe_router(creds: Arc<Credentials>) -> Router {
    fixture_router(LocalState {
        api: Router::new().route("/admin/api/probe/{id}", get(query_probe)),
        credentials: creds,
        public_origin: ORIGIN.into(),
        signed_in: Arc::new(AtomicBool::new(true)),
    })
}

async fn assert_outer_guard(app: &Router, path: &str, expected: StatusCode) {
    let req = Request::builder().uri(path).body(Body::empty()).unwrap();
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), expected);
}

#[tokio::test]
async fn workspace_fixture_preserves_path_query_and_outer_guards() {
    let creds = Arc::new(Credentials::new());
    let app = probe_router(creds.clone());
    let path = "/api/probe/example?mode=empty%20space";
    let req = authenticated(Method::GET, path, &creds, Body::empty());
    let body = checked(&app, req, StatusCode::OK).await;
    assert_eq!(body, json!({"id":"example","mode":"empty space"}));
    assert_outer_guard(&app, path, StatusCode::UNAUTHORIZED).await;
    assert_outer_guard(&app, "/not-an-api-path", StatusCode::NOT_FOUND).await;
}
