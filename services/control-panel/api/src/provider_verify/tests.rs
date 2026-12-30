//! External identity, error classification and bounded transport contracts.
use super::{
    diagnostics::{status_error, tls_error},
    identity::{github_bot_identity, github_user_identity, gitlab_user_identity},
    transport::bounded_json,
    *,
};
use crate::{
    accounts::{AuthType, Provider},
    policies::CommitIdentity,
};
use serde_json::{Value, json};
use std::time::Duration;

fn assert_github_user_default() {
    let github =
        json!({"login":"fixture","id":42,"name":"Fixture User","email":"commit@example.test"});
    assert_eq!(
        github_user_identity(&github),
        Some(CommitIdentity {
            name: "Fixture User".into(),
            email: "commit@example.test".into(),
        })
    );
    let github = json!({"login":"fixture","id":42,"name":null,"email":null});
    assert_eq!(
        github_user_identity(&github).unwrap().email,
        "42+fixture@users.noreply.github.com"
    );
    assert!(github_user_identity(&json!({"login":"fixture","id":0})).is_none());
}

fn assert_github_app_default() {
    let app = json!({"id":123,"slug":"fixture-agent","name":"Fixture Agent"});
    let bot = json!({"id":456,"login":"fixture-agent[bot]"});
    assert_eq!(
        github_bot_identity(&app, &bot),
        Some(CommitIdentity {
            name: "Fixture Agent".into(),
            email: "456+fixture-agent[bot]@users.noreply.github.com".into(),
        })
    );
    assert!(github_bot_identity(&app, &json!({"id":123,"login":"other[bot]"})).is_none());
    assert!(github_bot_identity(&app, &json!({"login":"fixture-agent[bot]"})).is_none());
}

fn assert_gitlab_user_default() {
    let gl = json!({"username":"fixture","name":"Fixture User","commit_email":"42-fixture@private.example.test","email":"primary@example.test","public_email":"public@example.test"});
    assert_eq!(
        gitlab_user_identity(&gl).unwrap().email,
        "42-fixture@private.example.test"
    );
    assert_eq!(
        gitlab_user_identity(&json!({"username":"fixture","email":"primary@example.test"}))
            .unwrap()
            .name,
        "fixture"
    );
    assert!(
        gitlab_user_identity(
            &json!({"username":"fixture","commit_email":"_private","email":"primary@example.test"})
        )
        .is_none()
    );
    assert!(gitlab_user_identity(&json!({"username":"fixture"})).is_none());
}

#[test]
fn automatic_commit_identity_matches_provider_git_defaults() {
    assert_github_user_default();
    assert_github_app_default();
    assert_gitlab_user_default();
}

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::get,
};

async fn serve_fixture(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (origin, server)
}

async fn github_identity_response(headers: HeaderMap) -> Json<Value> {
    assert_eq!(
        headers.get("authorization").unwrap(),
        "Bearer fixture-token"
    );
    Json(json!({"login":"fixture-user","id":42,"name":"Fixture User","email":null}))
}

async fn gitlab_identity_response(headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers.get("private-token").unwrap(), "fixture-token");
    Json(
        json!({"username":"fixture-user","id":42,"name":"Fixture User","commit_email":"42-fixture@private.example.test"}),
    )
}

async fn gitlab_job_response(headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers.get("job-token").unwrap(), "fixture-token");
    Json(
        json!({"id":91,"status":"running","user":{"username":"fixture-user"},
        "commit":{"author_email":"not-the-job@example.test"},"token":"fixture-secret"}),
    )
}

fn identity_router() -> Router {
    Router::new()
        .route("/user", get(github_identity_response))
        .route("/api/v4/user", get(gitlab_identity_response))
        .route("/api/v4/job", get(gitlab_job_response))
        .route(
            "/unavailable/api/v4/user",
            get(|| async { Json(json!({"username":"fixture-user","id":42})) }),
        )
}

fn job_response_is_scoped(result: &Value) {
    assert_eq!(result["access_mode"], "ci_job_token");
    assert_eq!(result["job_id"], 91);
    assert_eq!(result["job_status"], "running");
    assert!(result.get("username").is_none());
    assert!(!result.to_string().contains("fixture-secret"));
    assert!(!result.to_string().contains("not-the-job"));
}

fn preview_account(
    provider: Provider,
    auth_type: AuthType,
    base_url: String,
) -> crate::accounts::AccountPublic {
    serde_json::from_value(json!({
        "id":"fixture","alias":"fixture","provider":provider,"auth_type":auth_type,
        "base_url":base_url,"external_id":null,"verify_tls":true,"ca_cert_pem":null,
        "enabled":true,"created_at":"2026-01-01T00:00:00Z",
        "updated_at":"2026-01-01T00:00:00Z",
        "commit_identity":{"name":"Override","email":"override@example.test"},
    }))
    .unwrap()
}

async fn assert_verified_default(
    provider: Provider,
    auth_type: AuthType,
    base_url: String,
    expected: Value,
) {
    let account = preview_account(provider, auth_type, base_url);
    let result = verify(&ResolvedAccount {
        account,
        credential: zeroize::Zeroizing::new("fixture-token".into()),
    })
    .await
    .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["default_commit_identity"], expected);
    if auth_type == AuthType::JobToken {
        job_response_is_scoped(&result);
    }
    assert!(!result.to_string().contains("fixture-token"));
    assert!(!result.to_string().contains("override@example.test"));
}

async fn assert_github_preview(origin: &str) {
    assert_verified_default(
        Provider::Github,
        AuthType::GithubToken,
        origin.into(),
        json!({"name":"Fixture User","email":"42+fixture-user@users.noreply.github.com"}),
    )
    .await;
}

async fn assert_gitlab_previews(origin: &str) {
    for (auth, base, expected) in [
        (
            AuthType::PrivateToken,
            origin.into(),
            json!({"name":"Fixture User","email":"42-fixture@private.example.test"}),
        ),
        (
            AuthType::PrivateToken,
            format!("{origin}/unavailable"),
            Value::Null,
        ),
        (AuthType::JobToken, origin.into(), Value::Null),
    ] {
        assert_verified_default(Provider::Gitlab, auth, base, expected).await;
    }
}

#[tokio::test]
async fn verified_user_defaults_are_read_only_and_missing_metadata_is_not_fabricated() {
    let (origin, server) = serve_fixture(identity_router()).await;
    assert_github_preview(&origin).await;
    assert_gitlab_previews(&origin).await;
    server.abort();
}

#[derive(Clone, Copy)]
struct StatusCase {
    status: u16,
    auth: AuthType,
    body: &'static str,
    limited: bool,
    kind: VerifyErrorKind,
}

const STATUS_CASES: &[StatusCase] = &[
    StatusCase {
        status: 401,
        auth: AuthType::PrivateToken,
        body: r#"{"message":"401 Unauthorized"}"#,
        limited: false,
        kind: VerifyErrorKind::TokenRejected,
    },
    StatusCase {
        status: 401,
        auth: AuthType::PrivateToken,
        body: r#"{"error":"invalid_token"}"#,
        limited: false,
        kind: VerifyErrorKind::TokenRejected,
    },
    StatusCase {
        status: 401,
        auth: AuthType::Bearer,
        body: r#"{"error":"invalid_token","error_description":"Token is expired. You can either do re-authorization or token refresh."}"#,
        limited: false,
        kind: VerifyErrorKind::TokenExpired,
    },
    StatusCase {
        status: 401,
        auth: AuthType::PrivateToken,
        body: r#"{"error":"token_revoked"}"#,
        limited: false,
        kind: VerifyErrorKind::TokenRevoked,
    },
    StatusCase {
        status: 401,
        auth: AuthType::GithubApp,
        body: r#"{"error":"expired_token"}"#,
        limited: false,
        kind: VerifyErrorKind::AppRejected,
    },
    StatusCase {
        status: 403,
        auth: AuthType::PrivateToken,
        body: "null",
        limited: false,
        kind: VerifyErrorKind::Forbidden,
    },
    StatusCase {
        status: 403,
        auth: AuthType::GithubToken,
        body: "null",
        limited: true,
        kind: VerifyErrorKind::RateLimited,
    },
    StatusCase {
        status: 404,
        auth: AuthType::PrivateToken,
        body: "null",
        limited: false,
        kind: VerifyErrorKind::NotFound,
    },
    StatusCase {
        status: 429,
        auth: AuthType::PrivateToken,
        body: "null",
        limited: false,
        kind: VerifyErrorKind::RateLimited,
    },
    StatusCase {
        status: 503,
        auth: AuthType::PrivateToken,
        body: "null",
        limited: false,
        kind: VerifyErrorKind::ServerError,
    },
    StatusCase {
        status: 302,
        auth: AuthType::PrivateToken,
        body: "null",
        limited: false,
        kind: VerifyErrorKind::Redirect,
    },
    StatusCase {
        status: 400,
        auth: AuthType::PrivateToken,
        body: "null",
        limited: false,
        kind: VerifyErrorKind::HttpError,
    },
];

fn assert_tls_error_classification() {
    let wrapped = std::io::Error::other(rustls::Error::InvalidCertificate(
        rustls::CertificateError::UnknownIssuer,
    ));
    assert!(tls_error(&wrapped, 0));
    assert!(!tls_error(&std::io::Error::other("connection refused"), 0));
}

#[test]
fn typed_diagnostics_distinguish_confirmed_token_states_and_transport() {
    for case in STATUS_CASES {
        let body: Value = serde_json::from_str(case.body).unwrap();
        let error = status_error(
            StatusCode::from_u16(case.status).unwrap(),
            case.auth,
            Some(&body),
            case.limited,
        );
        assert_eq!(error.kind, case.kind);
        assert_eq!(error.provider_status, Some(case.status));
    }
    assert_tls_error_classification();
}

async fn expired_response() -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"error":"expired_token","detail":"fixture-sensitive-body"})),
    )
}

async fn forbidden_response() -> (StatusCode, &'static str) {
    (StatusCode::FORBIDDEN, "fixture-sensitive-body")
}

async fn limited_response() -> (StatusCode, [(&'static str, &'static str); 1], &'static str) {
    (
        StatusCode::FORBIDDEN,
        [("x-ratelimit-remaining", "0")],
        "fixture-sensitive-body",
    )
}

async fn redirect_response() -> (StatusCode, [(&'static str, &'static str); 1]) {
    (StatusCode::FOUND, [("location", "/must-not-follow")])
}

async fn unexpectedly_followed_redirect() -> StatusCode {
    panic!("redirect followed")
}

fn diagnostics_router() -> Router {
    Router::new()
        .route("/expired", get(expired_response))
        .route("/forbidden", get(forbidden_response))
        .route("/limited", get(limited_response))
        .route("/invalid", get(|| async { "not json" }))
        .route("/oversize", get(|| async { "x".repeat(1024 * 1024 + 1) }))
        .route("/redirect", get(redirect_response))
        .route("/must-not-follow", get(unexpectedly_followed_redirect))
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Json(json!({}))
            }),
        )
}

#[derive(Clone, Copy)]
struct HttpCase {
    path: &'static str,
    kind: VerifyErrorKind,
    status: Option<u16>,
}

const HTTP_CASES: &[HttpCase] = &[
    HttpCase {
        path: "expired",
        kind: VerifyErrorKind::TokenExpired,
        status: Some(401),
    },
    HttpCase {
        path: "forbidden",
        kind: VerifyErrorKind::Forbidden,
        status: Some(403),
    },
    HttpCase {
        path: "limited",
        kind: VerifyErrorKind::RateLimited,
        status: Some(403),
    },
    HttpCase {
        path: "invalid",
        kind: VerifyErrorKind::InvalidResponse,
        status: None,
    },
    HttpCase {
        path: "oversize",
        kind: VerifyErrorKind::ResponseTooLarge,
        status: None,
    },
    HttpCase {
        path: "redirect",
        kind: VerifyErrorKind::Redirect,
        status: Some(302),
    },
    HttpCase {
        path: "slow",
        kind: VerifyErrorKind::Timeout,
        status: None,
    },
];

fn diagnostic_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn assert_http_rejection(http: &reqwest::Client, origin: &str, case: &HttpCase) {
    let request = http
        .get(format!("{origin}/{}", case.path))
        .header("PRIVATE-TOKEN", "fixture-secret");
    let request = if case.path == "slow" {
        request.timeout(Duration::from_millis(100))
    } else {
        request
    };
    let error = bounded_json(request, AuthType::PrivateToken)
        .await
        .unwrap_err();
    assert_eq!(error.kind, case.kind, "{}", case.path);
    assert_eq!(error.provider_status, case.status);
    assert!(!error.to_string().contains("fixture-sensitive-body"));
    assert!(!error.to_string().contains("fixture-secret"));
}

async fn assert_connection_rejection(http: &reqwest::Client) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let error = bounded_json(
        http.get(format!("http://{address}/")),
        AuthType::PrivateToken,
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind, VerifyErrorKind::Connect);
}

#[tokio::test]
async fn bounded_http_diagnostics_do_not_forward_provider_bodies_or_redirect_credentials() {
    let (origin, server) = serve_fixture(diagnostics_router()).await;
    let http = diagnostic_client();
    for case in HTTP_CASES {
        assert_http_rejection(&http, &origin, case).await;
    }
    server.abort();
    assert_connection_rejection(&http).await;
}

#[test]
fn app_projection_rejects_mismatched_and_missing_ids() {
    let mut account = preview_account(
        Provider::Github,
        AuthType::GithubApp,
        "https://api.github.com".to_owned(),
    );
    account.external_id = Some("123".to_owned());
    let check = |json| projection::provider_verification_result(&account, json);
    assert!(check(json!({"id":123,"slug":"app"})).is_ok());
    assert!(check(json!({"id":999,"slug":"app"})).is_err());
    assert!(check(json!({"slug":"app"})).is_err());
    assert!(check(json!({"id":123,"slug":" "})).is_err());
}
