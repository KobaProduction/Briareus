use super::*;
use axum::{
    Json, Router,
    extract::{OriginalUri, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use briareus_git::application::SourceControl;
use briareus_git::policy::CommitIdentity;
use briareus_hand_core::{AccountDirectory, ResolvedAccount};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct Fixture {
    resolves: Arc<AtomicUsize>,
    anonymous_reads: AtomicUsize,
}

#[derive(Clone)]
struct FixtureDirectory {
    origin: String,
    resolves: Arc<AtomicUsize>,
}

impl FixtureDirectory {
    fn new(origin: &str, resolves: Arc<AtomicUsize>) -> Self {
        Self {
            origin: origin.to_owned(),
            resolves,
        }
    }
}

impl AccountDirectory for FixtureDirectory {
    fn provider(&self) -> &str {
        "gitlab"
    }

    async fn sources(&self) -> Result<Value, HandError> {
        Ok(json!({"sources":[],"count":0}))
    }

    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        if selector == "panel-denied" {
            return Err(HandError::Unauthorized);
        }
        self.resolves.fetch_add(1, Ordering::Relaxed);
        let auth = if selector.starts_with("job") {
            "job_token"
        } else if selector == "bearer" {
            "bearer"
        } else {
            "private_token"
        };
        let id = if selector == "fixture" {
            "fixture-id"
        } else {
            selector
        };
        let token = if selector == "fixture" {
            "fixture-token"
        } else {
            selector
        };
        serde_json::from_value(json!({
            "id":id,"alias":selector,"provider":"gitlab","auth_type":auth,
            "base_url":self.origin,"credential":token,"enabled":true,"verify_tls":true
        }))
        .map_err(|_| HandError::InvalidResponse)
    }
}
fn fixture_response_0(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(
        uri.query(),
        Some(
            "membership=true&owned=false&simple=true&page=1&per_page=100&order_by=path&sort=asc&search=repo"
        )
    );
    (
                    [
                        ("x-next-page", "2"),
                        ("x-total", "101"),
                        ("x-total-pages", "2"),
                    ],
                    Json(json!([{"id":7,"path_with_namespace":"team/sub/repo","runners_token":"fixture-secret"}])),
                )
                    .into_response()
}

fn fixture_response_1(_uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    Json(json!({"id":7,"path_with_namespace":"team/sub/repo","visibility":"private","runners_token":"fixture-secret","import_url":"https://fixture-secret@example.test/project"}))
                    .into_response()
}

fn fixture_response_2(_uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    Json(json!({"id":"abc","message":"subject"})).into_response()
}

fn fixture_response_3(_uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    Json(json!([{"new_path":"src/lib.rs","diff":"fixture"}])).into_response()
}

fn fixture_response_4(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(
        uri.query(),
        Some("page=1&per_page=100&ref_name=main&path=src%2Flib.rs")
    );
    ([("x-next-page", "2")], Json(json!([{"id":"abc"}]))).into_response()
}

fn fixture_response_5(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(uri.query(), Some("page=1&per_page=100&search=main"));
    (
        [("x-next-page", "")],
        Json(json!([{"name":"main","protected":true}])),
    )
        .into_response()
}

fn fixture_response_6(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(uri.query(), Some("per_page=100&page=1"));
    (
        [("x-next-page", "2")],
        Json(json!([{"name":"v1","commit":{"id":"abc"}}])),
    )
        .into_response()
}

fn fixture_response_7(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(
        uri.query(),
        Some("from=main&to=feature%2Fbranch&straight=true")
    );
    Json(json!({"compare_same_ref":false,"commits":[{"id":"abc"}],"diffs":[]})).into_response()
}

fn fixture_response_8(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(
        uri.query(),
        Some("path=src&ref=main&recursive=true&page=1&per_page=100")
    );
    (
        [("x-next-page", "2")],
        Json(json!([{"path":"src/fixture.bin","id":"blob","type":"blob"}])),
    )
        .into_response()
}

fn fixture_response_9(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(
        uri.query(),
        Some("scope=blobs&search=needle&page=1&per_page=100&ref=main")
    );
    (
        [("x-next-page", "2")],
        Json(json!([{"path":"src/fixture.bin","data":"needle"}])),
    )
        .into_response()
}

fn fixture_response_10(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(uri.query(), Some("ref=HEAD"));
    // Metadata may contain transformed text; only raw is the exact original bytes.
    Json(
        json!({"encoding":"base64","content":"YQ==","file_path":"src/fixture.bin",
                    "blob_id":"blob","commit_id":"pinned","last_commit_id":"last","size":4}),
    )
    .into_response()
}

fn fixture_response_11(uri: &axum::http::Uri, auth: Option<&str>) -> Response {
    assert_eq!(auth, Some("fixture-token"));
    assert_eq!(uri.query(), Some("ref=pinned"));
    (StatusCode::OK, vec![97u8, 255, 0, 98]).into_response()
}

fn fixture_response_12(_uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    Json(json!({
                "encoding":"base64","content":"YQ==","commit_id":"pinned","size":99}))
    .into_response()
}

fn fixture_response_13(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(uri.query(), Some("ref=pinned"));
    (StatusCode::OK, vec![97u8]).into_response()
}

fn fixture_response_14(_uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    Json(json!({
                "encoding":"base64","content":"YQ==","commit_id":"pinned","size":1}))
    .into_response()
}

fn fixture_response_15(uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    assert_eq!(uri.query(), Some("ref=pinned"));
    (
        StatusCode::FOUND,
        [("location", "https://127.0.0.1/private")],
    )
        .into_response()
}

fn fixture_response_16(_uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    Json(json!({
                "encoding":"base64","content":"YQ==","size":1}))
    .into_response()
}

fn fixture_response_17(_uri: &axum::http::Uri, _auth: Option<&str>) -> Response {
    panic!("unpinned raw read")
}

fn fixture_response_18(_uri: &axum::http::Uri, auth: Option<&str>) -> Response {
    if auth.is_some() {
        (StatusCode::FORBIDDEN, Json(json!({"message":"denied"}))).into_response()
    } else {
        Json(json!({"id":8,"visibility":"public"})).into_response()
    }
}
fn fixture_project(path: &str, uri: &axum::http::Uri, auth: Option<&str>) -> Option<Response> {
    match path {
        "/api/v4/projects" => Some(fixture_response_0(uri, auth)),
        "/api/v4/projects/team%2Fsub%2Frepo" => Some(fixture_response_1(uri, auth)),
        "/api/v4/projects/public%2Frepo" => Some(fixture_response_18(uri, auth)),
        _ => None,
    }
}

fn fixture_history_initial(
    path: &str,
    uri: &axum::http::Uri,
    auth: Option<&str>,
) -> Option<Response> {
    match path {
        "/api/v4/projects/team%2Fsub%2Frepo/repository/commits/feature%2Fbranch" => {
            Some(fixture_response_2(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/commits/feature%2Fbranch/diff" => {
            Some(fixture_response_3(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/commits" => {
            Some(fixture_response_4(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/branches" => {
            Some(fixture_response_5(uri, auth))
        }
        _ => None,
    }
}

fn fixture_history_remaining(
    path: &str,
    uri: &axum::http::Uri,
    auth: Option<&str>,
) -> Option<Response> {
    match path {
        "/api/v4/projects/team%2Fsub%2Frepo/repository/tags" => Some(fixture_response_6(uri, auth)),
        "/api/v4/projects/team%2Fsub%2Frepo/repository/compare" => {
            Some(fixture_response_7(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/tree" => Some(fixture_response_8(uri, auth)),
        "/api/v4/projects/team%2Fsub%2Frepo/search" => Some(fixture_response_9(uri, auth)),
        _ => None,
    }
}
fn fixture_history(path: &str, uri: &axum::http::Uri, auth: Option<&str>) -> Option<Response> {
    fixture_history_initial(path, uri, auth).or_else(|| fixture_history_remaining(path, uri, auth))
}

fn fixture_content_initial(
    path: &str,
    uri: &axum::http::Uri,
    auth: Option<&str>,
) -> Option<Response> {
    match path {
        "/api/v4/projects/team%2Fsub%2Frepo/repository/files/src%2Ffixture.bin" => {
            Some(fixture_response_10(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/files/src%2Ffixture.bin/raw" => {
            Some(fixture_response_11(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/files/mismatch" => {
            Some(fixture_response_12(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/files/mismatch/raw" => {
            Some(fixture_response_13(uri, auth))
        }
        _ => None,
    }
}

fn fixture_content_remaining(
    path: &str,
    uri: &axum::http::Uri,
    auth: Option<&str>,
) -> Option<Response> {
    match path {
        "/api/v4/projects/team%2Fsub%2Frepo/repository/files/redirect" => {
            Some(fixture_response_14(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/files/redirect/raw" => {
            Some(fixture_response_15(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/files/missing-commit" => {
            Some(fixture_response_16(uri, auth))
        }
        "/api/v4/projects/team%2Fsub%2Frepo/repository/files/missing-commit/raw" => {
            Some(fixture_response_17(uri, auth))
        }
        _ => None,
    }
}
fn fixture_content(path: &str, uri: &axum::http::Uri, auth: Option<&str>) -> Option<Response> {
    fixture_content_initial(path, uri, auth).or_else(|| fixture_content_remaining(path, uri, auth))
}
async fn fixture(
    State(state): State<Arc<Fixture>>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Response {
    let path = uri.0.path();
    let auth = headers.get("private-token").and_then(|v| v.to_str().ok());
    if auth.is_none() {
        state.anonymous_reads.fetch_add(1, Ordering::Relaxed);
    } else {
        assert_eq!(auth, Some("fixture-token"));
    }
    fixture_project(path, &uri.0, auth)
        .or_else(|| fixture_history(path, &uri.0, auth))
        .or_else(|| fixture_content(path, &uri.0, auth))
        .unwrap_or_else(|| {
            (StatusCode::NOT_FOUND, Json(json!({"message":"missing"}))).into_response()
        })
}

type TestApp = SourceControl<FixtureDirectory, GitLab>;

fn job_token_fixture(path: &str) -> Response {
    match path {
        "/api/v4/job"=>Json(json!({"id":91,"status":"running","pipeline":{"id":12,"project_id":7},"token":"fixture-secret","user":{"email":"not-a-signature@example.test"}})).into_response(),
        "/api/v4/projects/team%2Frepo/repository/branches"=>Json(json!([{"name":"main","commit":{"id":"abc"}}])).into_response(),
        "/api/v4/projects/team%2Frepo/repository/tags"=>Json(json!([{"name":"v1","commit":{"id":"abc"}}])).into_response(),
        "/api/v4/projects/team%2Frepo/merge_requests"=>Json(json!([])).into_response(),
        "/api/v4/projects/team%2Frepo/merge_requests/1"=>Json(json!({"iid":1,"state":"opened"})).into_response(),
        "/api/v4/projects/team%2Frepo/merge_requests/1/notes"=>Json(json!([])).into_response(),
        "/api/v4/projects/team%2Frepo/jobs/1/artifacts"=>vec![1u8,2,3].into_response(),
        _=>panic!("unsupported job-token provider request: {path}"),
    }
}

fn credential_default_fixture(path: &str, private: Option<&str>, bearer: Option<&str>) -> Response {
    match path {
        "/api/v4/projects/team%2Frepo/repository/files/fallback-down" if private.is_none() => {
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))).into_response()
        }
        "/api/v4/projects" => Json(json!([])).into_response(),
        "/api/v4/user" if private == Some("pat") || bearer == Some("Bearer bearer") => {
            Json(json!({"id":7,"username":"fixture"})).into_response()
        }
        "/api/v4/personal_access_tokens/self" => {
            (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
        }
        _ => (StatusCode::NOT_FOUND, Json(json!({}))).into_response(),
    }
}

async fn credential_fixture_response(
    uri: OriginalUri,
    headers: HeaderMap,
    calls: Arc<std::sync::Mutex<Vec<String>>>,
) -> Response {
    let path = uri.0.path();
    calls.lock().unwrap().push(path.into());
    let private = headers.get("private-token").and_then(|v| v.to_str().ok());
    let job = headers.get("job-token").and_then(|v| v.to_str().ok());
    let bearer = headers.get("authorization").and_then(|v| v.to_str().ok());
    if private == Some("bad") {
        return (StatusCode::UNAUTHORIZED, Json(json!({"message":"invalid"}))).into_response();
    }
    if job == Some("job-expired") {
        return (StatusCode::NOT_FOUND, Json(json!({"message":"missing"}))).into_response();
    }
    if job == Some("job") {
        return job_token_fixture(path);
    }
    credential_default_fixture(path, private, bearer)
}

fn credential_router(calls: Arc<std::sync::Mutex<Vec<String>>>) -> Router {
    Router::new().fallback(axum::routing::any(
        move |uri: OriginalUri, headers: HeaderMap| {
            let calls = calls.clone();
            async move { credential_fixture_response(uri, headers, calls).await }
        },
    ))
}

async fn credential_fixture_app() -> (
    TestApp,
    Arc<std::sync::Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let router = credential_router(calls.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let directory = FixtureDirectory::new(&origin, Arc::new(AtomicUsize::new(0)));
    let app = SourceControl::new(directory, GitLab::default()).unwrap();
    (app, calls, server)
}

async fn check_panel_denial(app: &TestApp) {
    let internal = app
        .read("list_projects", json!({"account_id":"panel-denied"}))
        .await
        .unwrap_err();
    assert!(matches!(internal, HandError::Unauthorized));
    assert!(!internal.is_caller_rejection());
}

async fn check_fallback_status(app: &TestApp) {
    for (path, code, rejected) in [("missing", 404, true), ("fallback-down", 503, false)] {
        let failure = app
            .read(
                "get_file",
                json!({"account_id":"pat","repository":"team/repo","path":path}),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(failure.root_cause(), HandError::UpstreamStatus(status) if *status == code)
        );
        assert_eq!(failure.is_caller_rejection(), rejected);
    }
}

async fn check_panel_and_fallback(app: &TestApp) {
    check_panel_denial(app).await;
    check_fallback_status(app).await;
}

async fn check_bad_listing(app: &TestApp) {
    let rejected = app
        .read("list_projects", json!({"account_id":"bad"}))
        .await
        .unwrap_err();
    assert!(matches!(rejected.root_cause(), HandError::Unauthorized));
    assert!(rejected.is_caller_rejection());
}

async fn check_bad_account_and_project(app: &TestApp) {
    for tool in ["account_status", "account_capabilities"] {
        let rejected = app
            .account(tool, json!({"account_id":"bad"}))
            .await
            .unwrap_err();
        assert!(matches!(rejected.root_cause(), HandError::Unauthorized));
        assert!(rejected.is_caller_rejection());
    }
    assert!(matches!(
        app.read(
            "project_status",
            json!({"account_id":"bad","project":"team/repo"})
        )
        .await,
        Err(HandError::Unauthorized)
    ));
}

async fn check_credential_rejections(app: &TestApp) {
    check_bad_listing(app).await;
    check_bad_account_and_project(app).await;
}

async fn check_pat_capabilities(app: &TestApp) {
    for account in ["pat", "bearer"] {
        let v = app
            .account("account_capabilities", json!({"account_id":account}))
            .await
            .unwrap();
        assert_eq!(v["provider_permissions_known"], false);
    }
}

async fn check_job_identity(app: &TestApp) {
    let status = app
        .account("account_status", json!({"account_id":"job"}))
        .await
        .unwrap();
    assert_eq!(status["authenticated_job"]["id"], 91);
    assert!(status["authenticated_user"].is_null());
    assert!(!status.to_string().contains("fixture-secret"));
    let caps = app
        .account("account_capabilities", json!({"account_id":"job"}))
        .await
        .unwrap();
    assert_eq!(caps["permission_scope"], "ci-job-endpoint-dependent");
    assert!(!caps.to_string().contains("repository_write"));
    assert!(matches!(
        app.account("account_status", json!({"account_id":"job-expired"}))
            .await,
        Err(HandError::UpstreamStatus(404))
    ));
}

async fn check_pat_and_job_identity(app: &TestApp) {
    check_pat_capabilities(app).await;
    check_job_identity(app).await;
}

async fn check_job_branch_and_tags(app: &TestApp) {
    let p = "team/repo";
    assert!(
        app.read("list_branches", json!({"account_id":"job","project":p}))
            .await
            .is_ok()
    );
    assert!(
        app.read("list_tags", json!({"account_id":"job","repository":p}))
            .await
            .is_ok()
    );
}

async fn check_job_merges(app: &TestApp) {
    let p = "team/repo";
    assert!(
        app.review(
            "list_merge_requests",
            json!({"account_id":"job","project":p})
        )
        .await
        .is_ok()
    );
    assert!(
        app.review(
            "get_merge_request",
            json!({"account_id":"job","project":p,"iid":1})
        )
        .await
        .is_ok()
    );
}

async fn check_job_notes_and_artifacts(app: &TestApp) {
    let p = "team/repo";
    assert!(
        app.collaborate(
            "list_notes",
            json!({"account_id":"job","project":p,"target":"merge_request","iid":1})
        )
        .await
        .is_ok()
    );
    assert!(
        app.ci(
            "download_job_artifacts",
            json!({"account_id":"job","project":p,"job_id":1})
        )
        .await
        .is_ok()
    );
}

async fn check_job_supported(app: &TestApp) {
    check_job_branch_and_tags(app).await;
    check_job_merges(app).await;
    check_job_notes_and_artifacts(app).await;
}

async fn check_denied_reads(app: &TestApp) {
    let p = "team/repo";
    assert!(matches!(
        app.read("list_projects", json!({"account_id":"job"})).await,
        Err(HandError::Invalid(_))
    ));
    assert!(matches!(
        app.read("list_projects", json!({"account_id":"public"}))
            .await,
        Err(HandError::Invalid(_))
    ));
    assert!(matches!(
        app.read(
            "get_commit",
            json!({"account_id":"job","repository":p,"ref":"main"})
        )
        .await,
        Err(HandError::Invalid(_))
    ));
}

async fn check_denied_notes_and_mutations(app: &TestApp) {
    let p = "team/repo";
    assert!(matches!(
        app.collaborate(
            "list_notes",
            json!({"account_id":"job","project":p,"target":"issue","iid":1})
        )
        .await,
        Err(HandError::Invalid(_))
    ));
    assert!(matches!(
        app.mutate(
            "create_branch",
            json!({"account_id":"job","repository":p,"branch":"new","from_branch":"main"})
        )
        .await,
        Err(HandError::Invalid(_))
    ));
}

async fn check_denied_local_git(app: &TestApp) {
    let p = "team/repo";
    assert!(matches!(
        app.local_git(
            "authorize_local_git",
            json!({"account_id":"job","repository":p,"destination":"projects/repo"}),
            &CommitIdentity::default()
        )
        .await,
        Err(HandError::Invalid(_))
    ));
    assert!(matches!(app.local_git("push_local_git",json!({"account_id":"job","repository":p,"destination":"projects/repo","branch":"main"}),&CommitIdentity::default()).await, Err(HandError::Invalid(_))));
}

async fn check_job_denied(app: &TestApp, calls: &Arc<std::sync::Mutex<Vec<String>>>) {
    let before = calls.lock().unwrap().len();
    check_denied_reads(app).await;
    check_denied_notes_and_mutations(app).await;
    check_denied_local_git(app).await;
    assert_eq!(before, calls.lock().unwrap().len());
}

#[tokio::test]
async fn credential_scope_is_fail_closed_and_job_token_uses_job_identity() {
    let (app, calls, server) = credential_fixture_app().await;
    check_panel_and_fallback(&app).await;
    check_credential_rejections(&app).await;
    check_pat_and_job_identity(&app).await;
    check_job_supported(&app).await;
    check_job_denied(&app, &calls).await;
    server.abort();
}

async fn owner_fixture_app() -> (TestApp, Arc<Fixture>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(Fixture::default());
    let router = Router::new()
        .fallback(get(fixture))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let directory = FixtureDirectory::new(&origin, state.resolves.clone());
    let app = SourceControl::new(directory, GitLab::default()).unwrap();

    (app, state, server)
}

async fn verify_project_listing(app: &TestApp) {
    let p = "team/sub/repo";
    let projects = app
        .read(
            "list_projects",
            json!({"account_id":"fixture","search":" repo "}),
        )
        .await
        .unwrap();
    assert_eq!(
        projects,
        json!({"account_id":"fixture-id","projects":[{"id":7,"path_with_namespace":p}],
            "page":1,"per_page":100,"next_page":"2","total":101,"total_pages":2})
    );
}

async fn verify_project_status(app: &TestApp) {
    let p = "team/sub/repo";
    let status = app
        .read(
            "project_status",
            json!({"account_id":"fixture","project":p}),
        )
        .await
        .unwrap();
    assert_eq!(
        status,
        json!({"account_id":"fixture-id","project":{"id":7,"path_with_namespace":p,"visibility":"private"}})
    );
}

async fn verify_commit(app: &TestApp) {
    let p = "team/sub/repo";
    let commit = app
        .read(
            "get_commit",
            json!({"account_id":"fixture","repository":p,"ref":"feature/branch"}),
        )
        .await
        .unwrap();
    assert_eq!(
        commit,
        json!({"profile_id":"fixture-id","project":p,"commit":{"id":"abc","message":"subject"},"diff":[{"new_path":"src/lib.rs","diff":"fixture"}]})
    );
}

async fn verify_commit_listing(app: &TestApp) {
    let p = "team/sub/repo";
    let commits = app
        .read(
            "list_commits",
            json!({"account_id":"fixture","project":p,"ref":"main","path":"src/lib.rs"}),
        )
        .await
        .unwrap();
    assert_eq!(
        commits,
        json!({"profile_id":"fixture-id","project":p,"commits":[{"id":"abc"}],"next_page":"2"})
    );
}

async fn verify_branches(app: &TestApp) {
    let p = "team/sub/repo";
    let branches = app
        .read(
            "list_branches",
            json!({"account_id":"fixture","project":p,"search":"main"}),
        )
        .await
        .unwrap();
    assert_eq!(
        branches,
        json!({"profile_id":"fixture-id","project":p,"branches":[{"name":"main","protected":true}],"next_page":""})
    );
}

async fn verify_tags_and_counts(app: &TestApp, state: &Arc<Fixture>) {
    let p = "team/sub/repo";
    let tags = app
        .read("list_tags", json!({"account_id":"fixture","repository":p}))
        .await
        .unwrap();
    assert_eq!(
        tags,
        json!({"repository":p,"tags":[{"name":"v1","sha":"abc"}],"page":1,"next_page":"2"})
    );
    assert_eq!(state.resolves.load(Ordering::Relaxed), 6);
    assert_eq!(state.anonymous_reads.load(Ordering::Relaxed), 0);
}

async fn verify_public_fallback(app: &TestApp, state: &Arc<Fixture>) {
    let public = app
        .read(
            "project_status",
            json!({"account_id":"fixture","project":"public/repo"}),
        )
        .await
        .unwrap();
    assert_eq!(
        public,
        json!({"account_id":"fixture-id","project":{"id":8,"visibility":"public"},"access_mode":"public_read_fallback"})
    );
    assert_eq!(state.anonymous_reads.load(Ordering::Relaxed), 1);
    assert_eq!(state.resolves.load(Ordering::Relaxed), 7);
}

async fn verify_compare(app: &TestApp) {
    let p = "team/sub/repo";
    let comparison=app.read("compare",json!({"account_id":"fixture","project":p,"from_ref":"main","to_ref":"feature/branch","straight":true})).await.unwrap();
    assert_eq!(
        comparison,
        json!({"profile_id":"fixture-id","project":p,"comparison":{"compare_same_ref":false,"commits":[{"id":"abc"}],"diffs":[]}})
    );
}

async fn verify_tree(app: &TestApp) {
    let p = "team/sub/repo";
    let tree = app
        .read(
            "list_tree",
            json!({"account_id":"fixture","project":p,"path":"src","recursive":true}),
        )
        .await
        .unwrap();
    assert_eq!(
        tree,
        json!({"profile_id":"fixture-id","project":p,"items":[{"path":"src/fixture.bin","id":"blob","type":"blob"}],
            "page":1,"per_page":100,"next_page":"2"})
    );
}

async fn verify_search(app: &TestApp) {
    let p = "team/sub/repo";
    let search = app
        .read(
            "search_code",
            json!({"account_id":"fixture","project":p,"search":"needle","ref":"main"}),
        )
        .await
        .unwrap();
    assert_eq!(
        search,
        json!({"profile_id":"fixture-id","project":p,"results":[{"path":"src/fixture.bin","data":"needle"}],
            "page":1,"per_page":100,"next_page":"2"})
    );
}

async fn verify_base64_file(app: &TestApp) {
    let p = "team/sub/repo";
    let file=app.read("get_file",json!({"account_id":"fixture","repository":p,"path":"src/fixture.bin","encoding":"base64"})).await.unwrap();
    assert_eq!(
        file,
        json!({"profile_id":"fixture-id","project":p,"path":"src/fixture.bin","ref":"HEAD","blob_id":"blob",
            "commit_id":"pinned","last_commit_id":"last","size":4,"content_base64":"Yf8AYg=="})
    );
}

async fn verify_utf8_file(app: &TestApp) {
    let p = "team/sub/repo";
    let text = app
        .read(
            "get_file",
            json!({"account_id":"fixture","repository":p,"path":"src/fixture.bin"}),
        )
        .await
        .unwrap();
    assert_eq!(text["content"], "a");
    assert!(text.get("content_base64").is_none());
}

async fn verify_inconsistent_files(app: &TestApp) {
    let p = "team/sub/repo";
    for path in ["mismatch", "missing-commit"] {
        assert!(matches!(
            app.read(
                "get_file",
                json!({"account_id":"fixture","repository":p,"path":path,"encoding":"base64"})
            )
            .await,
            Err(HandError::InvalidResponse)
        ));
    }
}

async fn verify_redirect_denial(app: &TestApp) {
    let p = "team/sub/repo";
    assert!(matches!(
        app.read(
            "get_file",
            json!({"account_id":"fixture","repository":p,"path":"redirect","encoding":"base64"})
        )
        .await,
        Err(HandError::Forbidden)
    ));
}

#[tokio::test]
async fn owner_directory_preserves_pagination_and_public_fallback() {
    let (app, state, server) = owner_fixture_app().await;
    verify_project_listing(&app).await;
    verify_project_status(&app).await;
    verify_commit(&app).await;
    verify_commit_listing(&app).await;
    verify_branches(&app).await;
    verify_tags_and_counts(&app, &state).await;
    verify_public_fallback(&app, &state).await;
    verify_compare(&app).await;
    verify_tree(&app).await;
    verify_search(&app).await;
    verify_base64_file(&app).await;
    verify_utf8_file(&app).await;
    verify_inconsistent_files(&app).await;
    verify_redirect_denial(&app).await;
    server.abort();
}
#[test]
fn project_metadata_omits_runner_credentials_and_import_secrets() {
    let source = json!({
        "id": 7, "path_with_namespace": "team/fork", "import_status": "finished",
        "runners_token": "fixture-runner-secret",
        "import_url": "https://fixture-secret@example.test/project",
        "import_error": "fixture-sensitive-error",
        "forked_from_project": {"id": 8, "path_with_namespace": "upstream/source",
            "runners_token": "fixture-parent-secret", "builds_token": "fixture-build-secret"}
    });
    let result = safe_project(source);
    assert_eq!(
        result,
        json!({"id":7,"path_with_namespace":"team/fork","import_status":"finished",
        "forked_from_project":{"id":8,"path_with_namespace":"upstream/source"}})
    );
}
