use super::*;
use axum::{
    Json, Router,
    extract::OriginalUri,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use briareus_git::domain::ForkInput;
use serde_json::Value;
use std::sync::{Arc, Mutex};

fn fork_target(namespace: &str, name: &str) -> ForkTarget {
    ForkTarget::parse(
        Provider::GitLab,
        &ForkInput {
            account_id: "fixture".into(),
            repository: "upstream/repo".into(),
            namespace: namespace.into(),
            name: name.into(),
        },
    )
    .unwrap()
}

fn created_project_reply(
    headers: HeaderMap,
    body: Value,
    creates: &Arc<Mutex<Vec<Value>>>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(headers["private-token"], "fixture-token");
    let path = body["path"].as_str().unwrap().to_owned();
    let visibility = body["visibility"].as_str().unwrap().to_owned();
    let ns = if body.get("namespace_id").is_some() {
        "team/sub"
    } else {
        "me"
    };
    creates.lock().unwrap().push(body);
    (
        StatusCode::CREATED,
        Json(json!({"id":11,"path":path,
        "path_with_namespace":format!("{ns}/{path}"),
        "visibility":if path=="wrong-visibility"{"public"}else{visibility.as_str()},
        "default_branch":"main"})),
    )
}

fn forked_project_reply(
    uri: OriginalUri,
    body: Value,
    seen: &Arc<Mutex<Vec<Value>>>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(uri.0.path(), "/api/v4/projects/upstream%2Frepo/fork");
    seen.lock().unwrap().push(body);
    (
        StatusCode::CREATED,
        Json(json!({"id":10,"path_with_namespace":"team/sub/copy",
        "visibility":"private","import_status":"scheduled"})),
    )
}

fn provision_base_router() -> Router {
    Router::new()
        .route(
            "/api/v4/user",
            get(|| async { Json(json!({"username":"me","id":9})) }),
        )
        .route(
            "/api/v4/namespaces/{namespace}",
            get(|uri: OriginalUri, headers: HeaderMap| async move {
                assert_eq!(uri.0.path(), "/api/v4/namespaces/team%2Fsub");
                assert_eq!(headers["private-token"], "fixture-token");
                Json(json!({"id":8,"full_path":"team/sub"}))
            }),
        )
}

fn provision_create_router(router: Router, creates: Arc<Mutex<Vec<Value>>>) -> Router {
    router.route(
        "/api/v4/projects",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let creates = creates.clone();
            async move { created_project_reply(headers, body, &creates) }
        }),
    )
}

fn provision_fork_router(router: Router, seen: Arc<Mutex<Vec<Value>>>) -> Router {
    router.route(
        "/api/v4/projects/{project}/fork",
        post(move |uri: OriginalUri, Json(body): Json<Value>| {
            let seen = seen.clone();
            async move { forked_project_reply(uri, body, &seen) }
        }),
    )
}

fn provision_router(seen: Arc<Mutex<Vec<Value>>>, creates: Arc<Mutex<Vec<Value>>>) -> Router {
    let router = provision_base_router();
    let router = provision_create_router(router, creates);
    provision_fork_router(router, seen)
}

async fn provision_fixture() -> (
    ResolvedAccount,
    Arc<Mutex<Vec<Value>>>,
    Arc<Mutex<Vec<Value>>>,
    tokio::task::JoinHandle<()>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let creates = Arc::new(Mutex::new(Vec::new()));
    let router = provision_router(seen.clone(), creates.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let account: ResolvedAccount = serde_json::from_value(json!({"id":"fixture","alias":"fixture",
        "provider":"gitlab","auth_type":"private_token","base_url":origin,
        "credential":"fixture-token","enabled":true,"verify_tls":true}))
    .unwrap();
    (account, seen, creates, server)
}

async fn verify_nested_fork(account: &ResolvedAccount, seen: &Arc<Mutex<Vec<Value>>>) {
    let target = fork_target("team/sub", "copy");
    let result = GitLab::default()
        .fork(account.clone(), target)
        .await
        .unwrap();
    let value = serde_json::to_value(result).unwrap();
    assert_eq!(value["repository"], "team/sub/copy");
    assert_eq!(value["accepted"], true);
    assert_eq!(value["ready"], false);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![json!({"namespace_id":8,"name":"copy","path":"copy","visibility":"private"})]
    );
}

async fn verify_team_creation(account: &ResolvedAccount) {
    let operation=CreateOperation::parse(Provider::GitLab,json!({"account_id":"fixture","name":"copy","namespace":"team/sub","initialize_with_readme":true})).unwrap();
    let result = GitLab::default()
        .create(account.clone(), operation)
        .await
        .unwrap();
    assert_eq!(
        result,
        json!({"created":true,"account_id":"fixture","id":11,"path_with_namespace":"team/sub/copy",
            "url":null,"visibility":"private","default_branch":"main"})
    );
}

async fn verify_personal_creation(account: &ResolvedAccount) {
    let personal = CreateOperation::parse(
        Provider::GitLab,
        json!({"account_id":"fixture","name":"personal","visibility":"internal"}),
    )
    .unwrap();
    let result = GitLab::default()
        .create(account.clone(), personal)
        .await
        .unwrap();
    assert_eq!(result["path_with_namespace"], "me/personal");
}

async fn verify_wrong_visibility(account: &ResolvedAccount) {
    let wrong = CreateOperation::parse(
        Provider::GitLab,
        json!({"account_id":"fixture","name":"wrong-visibility"}),
    )
    .unwrap();
    assert!(matches!(
        GitLab::default().create(account.clone(), wrong).await,
        Err(HandError::InvalidResponse)
    ));
}

async fn verify_job_creation_denied(account: &ResolvedAccount) {
    let mut job = account.clone();
    job.auth_type = "job_token".into();
    let operation = CreateOperation::parse(
        Provider::GitLab,
        json!({"account_id":"fixture","name":"copy"}),
    )
    .unwrap();
    assert!(matches!(
        GitLab::default().create(job, operation).await,
        Err(HandError::Invalid(_))
    ));
}

fn verify_project_submissions(creates: &Arc<Mutex<Vec<Value>>>) {
    assert_eq!(
        *creates.lock().unwrap(),
        vec![
            json!({"name":"copy","path":"copy","visibility":"private","description":"","initialize_with_readme":true,"namespace_id":8}),
            json!({"name":"personal","path":"personal","visibility":"internal","description":"","initialize_with_readme":false}),
            json!({"name":"wrong-visibility","path":"wrong-visibility","visibility":"private","description":"","initialize_with_readme":false})
        ]
    );
}

#[tokio::test]
async fn nested_namespace_fork_preserves_exact_encoding_and_private_visibility() {
    let (account, seen, creates, server) = provision_fixture().await;
    verify_nested_fork(&account, &seen).await;
    verify_team_creation(&account).await;
    verify_personal_creation(&account).await;
    verify_wrong_visibility(&account).await;
    verify_job_creation_denied(&account).await;
    verify_project_submissions(&creates);
    server.abort();
}
fn denial_namespace_reply(namespace: String) -> (StatusCode, Json<Value>) {
    if namespace == "missing" {
        (StatusCode::NOT_FOUND, Json(json!({"message":"Not found"})))
    } else {
        (StatusCode::OK, Json(json!({"id":8,"full_path":namespace})))
    }
}

fn denial_fork_reply(
    body: Value,
    submissions: &Arc<Mutex<Vec<String>>>,
) -> (StatusCode, [(&'static str, &'static str); 1], Json<Value>) {
    let name = body["name"].as_str().unwrap().to_owned();
    submissions.lock().unwrap().push(name.clone());
    if name == "failed-import" {
        (
            StatusCode::CREATED,
            [("x-request-id", "GL-FORK")],
            Json(json!({"id":10,"path_with_namespace":"team/failed-import",
                "visibility":"private","import_status":"failed"})),
        )
    } else {
        (
            StatusCode::FORBIDDEN,
            [("x-request-id", "GL-FORK")],
            Json(json!({"message":["Namespace is not valid",
                "User is not allowed to import projects"],"secret":"fixture-secret"})),
        )
    }
}

fn denial_create_reply(
    body: Value,
    submissions: &Arc<Mutex<Vec<String>>>,
) -> (StatusCode, [(&'static str, &'static str); 1], Json<Value>) {
    submissions
        .lock()
        .unwrap()
        .push(body["name"].as_str().unwrap().to_owned());
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        [("x-request-id", "GL-CREATE")],
        Json(json!({"message":"invalid"})),
    )
}

fn denial_namespace_route() -> Router {
    Router::new().route(
        "/api/v4/namespaces/{namespace}",
        get(
            |axum::extract::Path(namespace): axum::extract::Path<String>| async move {
                denial_namespace_reply(namespace)
            },
        ),
    )
}

fn denial_fork_route(router: Router, submissions: Arc<Mutex<Vec<String>>>) -> Router {
    router.route(
        "/api/v4/projects/{project}/fork",
        post(move |Json(body): Json<Value>| {
            let submissions = submissions.clone();
            async move { denial_fork_reply(body, &submissions) }
        }),
    )
}

fn denial_create_route(router: Router, submissions: Arc<Mutex<Vec<String>>>) -> Router {
    router.route(
        "/api/v4/projects",
        post(move |Json(body): Json<Value>| {
            let submissions = submissions.clone();
            async move { denial_create_reply(body, &submissions) }
        }),
    )
}

async fn denial_fixture() -> (
    ResolvedAccount,
    Arc<Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    let submissions = Arc::new(Mutex::new(Vec::new()));
    let router = denial_create_route(
        denial_fork_route(denial_namespace_route(), submissions.clone()),
        submissions.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let account: ResolvedAccount = serde_json::from_value(json!({"id":"fixture","alias":"fixture",
        "provider":"gitlab","auth_type":"private_token","base_url":origin,
        "credential":"fixture-token","enabled":true,"verify_tls":true}))
    .unwrap();
    (account, submissions, server)
}

async fn verify_namespace_denial(account: &ResolvedAccount) {
    let provider = GitLab::default();
    let error = provider
        .fork(account.clone(), fork_target("missing", "denied"))
        .await
        .map(|_| ())
        .expect_err("namespace denial")
        .to_string();
    assert!(
        error.contains("gitlab.fork.namespace") && error.contains("HTTP 404"),
        "{error}"
    );
}

async fn verify_fork_denial(account: &ResolvedAccount) {
    let provider = GitLab::default();
    let error = provider
        .fork(account.clone(), fork_target("team", "denied"))
        .await
        .map(|_| ())
        .expect_err("fork denial")
        .to_string();
    assert!(
        error.contains("gitlab.fork.submit")
            && error.contains("HTTP 403")
            && error.contains("GL-FORK"),
        "{error}"
    );
    assert!(error.contains("service accounts require an eligible group namespace"));
    assert!(!error.contains("fixture-secret"));
}

async fn verify_import_failed_receipt(account: &ResolvedAccount) {
    let provider = GitLab::default();
    let result = provider
        .fork(account.clone(), fork_target("team", "failed-import"))
        .await
        .unwrap();
    let result = serde_json::to_value(result).unwrap();
    assert_eq!(result["accepted"], true);
    assert_eq!(result["ready"], false);
    assert_eq!(result["import_status"], "failed");
}

async fn verify_create_denial(account: &ResolvedAccount) {
    let provider = GitLab::default();
    let input = CreateOperation::parse(
        Provider::GitLab,
        json!({"account_id":"fixture","name":"conflict","namespace":"team"}),
    )
    .unwrap();
    let error = provider
        .create(account.clone(), input)
        .await
        .expect_err("creation denial")
        .to_string();
    assert!(
        error.contains("gitlab.create.submit")
            && error.contains("HTTP 422")
            && error.contains("GL-CREATE"),
        "{error}"
    );
}

fn verify_rejected_submissions(submissions: &Arc<Mutex<Vec<String>>>) {
    assert_eq!(
        *submissions.lock().unwrap(),
        ["denied", "failed-import", "conflict"]
    );
}

#[tokio::test]
async fn provisioning_denials_and_failed_import_are_distinct_and_not_replayed() {
    let (account, submissions, server) = denial_fixture().await;
    verify_namespace_denial(&account).await;
    verify_fork_denial(&account).await;
    verify_import_failed_receipt(&account).await;
    verify_create_denial(&account).await;
    verify_rejected_submissions(&submissions);
    server.abort();
}
