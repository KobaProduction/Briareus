use super::*;
use axum::{
    Json, Router,
    extract::{OriginalUri, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use briareus_git::application::SourceControl;
use briareus_hand_core::{AccountDirectory, ResolvedAccount};
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Default)]
struct Fixture {
    resolves: AtomicUsize,
    reads: AtomicUsize,
}

#[derive(Clone)]
struct FixtureDirectory {
    state: Arc<Fixture>,
}

impl AccountDirectory for FixtureDirectory {
    fn provider(&self) -> &str {
        "github"
    }
    async fn sources(&self) -> Result<Value, HandError> {
        Ok(json!({"sources":[],"count":0}))
    }
    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        self.state.resolves.fetch_add(1, Ordering::Relaxed);
        let id = if selector == "reader" {
            "reader"
        } else {
            "fixture"
        };
        serde_json::from_value(json!({"id":id,"alias":id,"provider":"github",
                "auth_type":"github_token","base_url":"https://api.github.com",
                "credential":format!("{id}-token"),"enabled":true,"verify_tls":true}))
        .map_err(|_| HandError::InvalidResponse)
    }
}

fn commit() -> Value {
    json!({"sha":"abc","commit":{"message":"subject","tree":{"sha":"tree"},
            "author":{"name":"A","email":"a@example.test","date":"2026-01-01"},
            "committer":{"name":"C","email":"c@example.test","date":"2026-01-02"},
            "verification":{"verified":true,"reason":"valid","signature":"fixture-signature","payload":"fixture-payload"}},
            "author":{"login":"alice","id":9,"type":"User"},"committer":null,
            "parents":[{"sha":"parent"}],"files":[{"filename":"src/lib.rs","status":"modified","additions":1,"deletions":2}]})
}

fn expect_feature_ref(uri: &axum::http::Uri) {
    assert_eq!(uri.query(), Some("ref=feature%2Fbranch"));
}

fn search_result(public: bool) -> Value {
    if public {
        json!({"total_count":1,"items":[{
            "name":"fixture.bin","path":"src/fixture.bin","sha":"blob",
            "repository":{"full_name":"upstream/repo","private":false}
        }]})
    } else {
        json!({"total_count":1,"items":[{
            "name":"private.bin","path":"private.bin","sha":"private",
            "repository":{"full_name":"upstream/private","private":true}
        }]})
    }
}

fn assert_fixture_access(path: &str, auth: Option<&str>) {
    assert!(
        !path.contains("/private/"),
        "public reader must not read private content"
    );
    assert!(
        auth.is_none()
            || auth == Some("Bearer fixture-token")
            || auth == Some("Bearer reader-token")
    );
}

fn directory_content_fixture() -> Response {
    Json(json!([{"name":"fixture.bin","path":"src/fixture.bin",
        "type":"file","size":4,"sha":"blob"}]))
    .into_response()
}

fn file_content_fixture() -> Response {
    Json(json!({"type":"file","encoding":"base64",
        "content":"Yf8A\nYg==","path":"src/fixture.bin",
        "size":4,"sha":"blob"}))
    .into_response()
}

fn content_fixture(uri: &axum::http::Uri) -> Option<Response> {
    match uri.path() {
        "/repos/upstream/repo/contents/src" => {
            expect_feature_ref(uri);
            Some(directory_content_fixture())
        }
        "/repos/upstream/repo/contents/src/fixture.bin" => {
            expect_feature_ref(uri);
            Some(file_content_fixture())
        }
        _ => None,
    }
}

fn ref_fixture(uri: &axum::http::Uri) -> Option<Response> {
    match uri.path() {
        "/repos/upstream/repo/tags" => {
            assert_eq!(uri.query(), Some("per_page=100&page=1"));
            Some(Json(json!([{"name":"v1","commit":{"sha":"abc"}}])).into_response())
        }
        "/repos/upstream/repo/branches" => {
            assert_eq!(uri.query(), Some("per_page=100"));
            Some(
                Json(
                    json!([{"name":"main","protected":true,"commit":{"sha":"abc"}},
                {"name":"Release","protected":false,"commit":{"sha":"def"}}]),
                )
                .into_response(),
            )
        }
        _ => None,
    }
}

fn history_fixture(uri: &axum::http::Uri) -> Option<Response> {
    match uri.path() {
        "/repos/upstream/repo/commits/feature%2Fbranch" => Some(Json(commit()).into_response()),
        "/repos/upstream/repo/commits" => {
            assert_eq!(
                uri.query(),
                Some("per_page=50&page=1&sha=main&path=src%2Flib.rs")
            );
            Some(Json(json!([commit()])).into_response())
        }
        _ => None,
    }
}

fn compare_fixture(uri: &axum::http::Uri) -> Option<Response> {
    if uri.path() != "/repos/upstream/repo/compare/main...feature%2Fbranch" {
        return None;
    }
    Some(
        Json(json!({"status":"ahead","ahead_by":1,
        "behind_by":0,"total_commits":1,
        "files":[{"filename":"src/fixture.bin","status":"added",
            "additions":1,"deletions":0,"patch":"ignored"}]}))
        .into_response(),
    )
}

fn search_fixture(uri: &axum::http::Uri, auth: Option<&str>) -> Option<Response> {
    if uri.path() != "/search/code" {
        return None;
    }
    let public = uri.query() == Some("q=needle+repo%3Aupstream%2Frepo&per_page=30&page=1");
    if !public {
        assert_eq!(auth, Some("Bearer reader-token"));
    }
    Some(Json(search_result(public)).into_response())
}

fn fixture_response(uri: &axum::http::Uri, auth: Option<&str>) -> Response {
    content_fixture(uri)
        .or_else(|| history_fixture(uri))
        .or_else(|| ref_fixture(uri))
        .or_else(|| compare_fixture(uri))
        .or_else(|| search_fixture(uri, auth))
        .unwrap_or_else(|| {
            (StatusCode::NOT_FOUND, Json(json!({"message":"missing"}))).into_response()
        })
}

async fn fixture(
    State(state): State<Arc<Fixture>>,
    uri: OriginalUri,
    headers: HeaderMap,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok());
    let path = uri.0.path();
    state.reads.fetch_add(1, Ordering::Relaxed);
    if path == "/repos/upstream/repo" || path == "/repos/upstream/private" {
        assert!(auth.is_none() || auth == Some("Bearer reader-token"));
        return Json(json!({"private":path.ends_with("/private")})).into_response();
    }
    assert_fixture_access(path, auth);
    fixture_response(&uri.0, auth)
}

type FixtureApp = SourceControl<FixtureDirectory, GitHub>;

async fn start_fixture() -> (
    FixtureApp,
    Arc<Fixture>,
    tokio::task::JoinHandle<()>,
    String,
) {
    let state = Arc::new(Fixture::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .fallback(get(fixture))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let directory = FixtureDirectory {
        state: state.clone(),
    };
    let provider = GitHub {
        origin: origin.clone(),
        ..GitHub::default()
    }
    .with_read_settings("reader".into(), false, BTreeSet::from(["release".into()]));
    let app = SourceControl::new(directory, provider).unwrap();
    (app, state, server, origin)
}

fn default_read_app(state: Arc<Fixture>, origin: String) -> FixtureApp {
    let directory = FixtureDirectory {
        state: state.clone(),
    };
    SourceControl::new(
        directory,
        GitHub {
            origin,
            ..GitHub::default()
        },
    )
    .unwrap()
}

fn check_commit_fields(data: &Value) {
    assert_eq!(data["sha"], "abc");
    assert_eq!(data["tree_sha"], "tree");
    assert_eq!(
        data["author"],
        json!({"name":"A","email":"a@example.test",
        "date":"2026-01-01","login":"alice","id":9,"type":"User"})
    );
    assert_eq!(data["committer"]["id"], Value::Null);
    assert_eq!(data["verification"]["signature"], "fixture-signature");
    assert_eq!(data["parents"], json!(["parent"]));
    assert_eq!(
        data["files"],
        json!([{"filename":"src/lib.rs",
        "status":"modified","additions":1,"deletions":2,"patch":null}])
    );
}

async fn verify_commit(app: &FixtureApp) {
    let data = app
        .read(
            "get_commit",
            json!({
                "account_id":"fixture","repository":"upstream/repo","ref":"feature/branch",
            }),
        )
        .await
        .unwrap();
    check_commit_fields(&data);
}

async fn verify_commit_history(app: &FixtureApp) {
    let history=app.read("list_commits",json!({"account_id":"fixture","repository":"upstream/repo","ref":"main","path":"src/lib.rs"})).await.unwrap();
    assert_eq!(history["page"], 1);
    assert!(history["commits"][0].get("tree_sha").is_none());
    assert!(
        history["commits"][0]["verification"]
            .get("signature")
            .is_none()
    );
    assert_eq!(
        history["commits"][0]["verification"]["signature_present"],
        true
    );
}

async fn verify_tags(app: &FixtureApp) {
    let tags = app
        .read(
            "list_tags",
            json!({"account_id":"fixture","repository":"upstream/repo","page":0,"per_page":200}),
        )
        .await
        .unwrap();
    assert_eq!(
        tags,
        json!({"repository":"upstream/repo","tags":[{"name":"v1","sha":"abc"}],"page":0})
    );
}

async fn verify_branches(app: &FixtureApp, state: &Arc<Fixture>) {
    let branches = app
        .read(
            "list_branches",
            json!({"account_id":"fixture","repository":"upstream/repo"}),
        )
        .await
        .unwrap();
    assert_eq!(branches["branches"][0]["mutation_allowed"], true);
    assert_eq!(branches["branches"][0]["github_protected"], true);
    assert_eq!(branches["branches"][1]["bridge_reserved"], true);
    assert_eq!(branches["branches"][1]["mutation_allowed"], false);
    assert_eq!(state.resolves.load(Ordering::Relaxed), 4);
}

async fn verify_anonymous_tags(app: &FixtureApp, state: &Arc<Fixture>) {
    let tags = app
        .read(
            "list_tags",
            json!({"account_id":"anonymous","repository":"upstream/repo"}),
        )
        .await
        .unwrap();
    assert_eq!(tags["tags"][0]["name"], "v1");
    assert_eq!(state.resolves.load(Ordering::Relaxed), 5);
}

async fn verify_denials(app: &FixtureApp, state: &Arc<Fixture>) {
    let before = state.reads.load(Ordering::Relaxed);
    assert!(matches!(
        app.read(
            "list_tags",
            json!({"account_id":"public","repository":"upstream/private"})
        )
        .await,
        Err(HandError::Forbidden)
    ));
    assert_eq!(state.reads.load(Ordering::Relaxed), before + 1);
    assert_eq!(state.resolves.load(Ordering::Relaxed), 6);
    assert!(matches!(app.read("search_code",json!({"account_id":"public","repository":"upstream/repo","query":"repo:upstream/private needle"})).await,
            Err(HandError::Forbidden)));
    assert_eq!(state.resolves.load(Ordering::Relaxed), 7);
}

async fn verify_public_tags(app: &FixtureApp, state: &Arc<Fixture>) {
    let tags = app
        .read(
            "list_tags",
            json!({"account_id":"public","repository":"upstream/repo"}),
        )
        .await
        .unwrap();
    assert_eq!(tags["tags"][0]["sha"], "abc");
    assert_eq!(state.resolves.load(Ordering::Relaxed), 7);
}

async fn verify_directory(app: &FixtureApp) {
    let directory=app.read("list_directory",json!({"account_id":"fixture","repository":"upstream/repo","path":"src","ref":"feature/branch"})).await.unwrap();
    assert_eq!(
        directory,
        json!({"repository":"upstream/repo","path":"src","ref":"feature/branch","entries":[
            {"name":"fixture.bin","path":"src/fixture.bin","type":"file","size":4,"sha":"blob"}]})
    );
}

async fn verify_files(app: &FixtureApp) {
    for (encoding, field, expected) in [
        ("utf-8", "content", "a\u{fffd}\0b"),
        ("base64", "content_base64", "Yf8AYg=="),
    ] {
        let file=app.read("get_file",json!({"account_id":"fixture","repository":"upstream/repo","path":"src/fixture.bin","ref":"feature/branch","encoding":encoding})).await.unwrap();
        assert_eq!(file[field], expected);
        assert_eq!(file["sha"], "blob");
        assert_eq!(file["size"], 4);
        assert!(
            file.get(if field == "content" {
                "content_base64"
            } else {
                "content"
            })
            .is_none()
        );
    }
}

async fn verify_compare(app: &FixtureApp) {
    let comparison=app.read("compare",json!({"account_id":"fixture","repository":"upstream/repo","base":"main","head":"feature/branch"})).await.unwrap();
    assert_eq!(
        comparison,
        json!({"repository":"upstream/repo","base":"main","head":"feature/branch","status":"ahead","ahead_by":1,
            "behind_by":0,"total_commits":1,"files":[{"filename":"src/fixture.bin","status":"added","additions":1,"deletions":0}]})
    );
}

async fn verify_search(app: &FixtureApp) {
    let search = app
        .read(
            "search_code",
            json!({"account_id":"public","repository":"upstream/repo","query":"needle"}),
        )
        .await
        .unwrap();
    assert_eq!(
        search,
        json!({"repository":"upstream/repo","total_count":1,"items":[{"name":"fixture.bin","path":"src/fixture.bin","sha":"blob"}],"page":1})
    );
}

#[tokio::test]
async fn owner_directory_and_native_reads_preserve_provider_results() {
    let (app, state, server, origin) = start_fixture().await;
    verify_commit(&app).await;
    verify_commit_history(&app).await;
    verify_tags(&app).await;
    verify_branches(&app, &state).await;
    verify_anonymous_tags(&app, &state).await;
    verify_denials(&app, &state).await;
    let app = default_read_app(state.clone(), origin);
    verify_public_tags(&app, &state).await;
    verify_directory(&app).await;
    verify_files(&app).await;
    verify_compare(&app).await;
    verify_search(&app).await;
    server.abort();
}
