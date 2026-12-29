use super::*;

fn verification_router() -> axum::Router {
    use axum::{Json, Router, http::HeaderMap, routing::get};
    Router::new().route(
        "/api/v4/user",
        get(|headers: HeaderMap| async move {
            assert_eq!(
                headers.get("PRIVATE-TOKEN").unwrap(),
                "fixture-private-token"
            );
            Json(json!({
                "id":42, "username":"fixture", "name":"Fixture User",
                "commit_email":"fixture@example.test",
                "secret":"provider-response-must-not-leak"
            }))
        }),
    )
}

fn gitlab_fixture_account(base_url: String) -> RevisionedAccount {
    RevisionedAccount {
        public: crate::AccountPublic {
            id: uuid::Uuid::new_v4().to_string(),
            alias: "fixture".into(),
            provider: "gitlab".into(),
            auth_type: "private_token".into(),
            base_url,
            external_id: None,
            verify_tls: true,
            ca_cert_pem: None,
            enabled: true,
            created_at: "2026-12-05T05:26:33Z".into(),
            updated_at: "2026-12-05T05:26:33Z".into(),
            commit_identity: None,
            revision: 1,
        },
        credential: Zeroizing::new("fixture-private-token".into()),
    }
}

async fn start_verification_fixture() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let task =
        tokio::spawn(async move { axum::serve(listener, verification_router()).await.unwrap() });
    (base_url, task)
}

const VERIFICATION_ROUTES: [(ProviderHand, &str, &str); 8] = [
    (ProviderHand::Waylane, "waylane_api_key", "/api/admin"),
    (ProviderHand::Github, "github_app", "/app"),
    (ProviderHand::Github, "github_token", "/user"),
    (ProviderHand::Gitlab, "job_token", "/api/v4/job"),
    (ProviderHand::Gitlab, "private_token", "/api/v4/user"),
    (
        ProviderHand::Grafana,
        "grafana_service_token",
        "/api/search?limit=1",
    ),
    (
        ProviderHand::Signoz,
        "signoz_api_key",
        "/api/v1/service_accounts/me",
    ),
    (
        ProviderHand::Coolify,
        "coolify_api_token",
        "/api/v1/teams/current",
    ),
];

#[test]
fn provider_paths_keep_authentication_and_owner_boundaries() {
    let mut account = gitlab_fixture_account("http://fixture.test".into());
    for (owner, auth, path) in VERIFICATION_ROUTES {
        account.public.auth_type = auth.into();
        assert_eq!(verification_path(&account, owner), path);
    }
}

#[test]
fn grafana_provider_verification_requires_array_body() {
    let account = gitlab_fixture_account("http://fixture.test".into());
    assert!(!valid_provider_reply(
        &json!({}),
        &account,
        ProviderHand::Grafana
    ));
    assert!(valid_provider_reply(
        &json!([]),
        &account,
        ProviderHand::Grafana
    ));
}

#[test]
fn provider_reply_requires_identity_or_expected_shape() {
    let mut account = gitlab_fixture_account("http://fixture.test".into());
    assert!(!valid_provider_reply(
        &json!({"status":"active"}),
        &account,
        ProviderHand::Gitlab
    ));
    account.public.auth_type = "job_token".into();
    assert!(!valid_provider_reply(
        &json!({"id":0,"status":"active"}),
        &account,
        ProviderHand::Gitlab
    ));
    assert!(valid_provider_reply(
        &json!({"id":7,"status":"active"}),
        &account,
        ProviderHand::Gitlab
    ));
}

#[test]
fn github_bot_identity_requires_matching_login_and_positive_id() {
    let app = json!({"name":"Example","slug":"example"});
    assert!(github_bot_identity(&json!({"login":"other[bot]","id":9}), &app, "example").is_none());
    assert!(
        github_bot_identity(&json!({"login":"example[bot]","id":0}), &app, "example").is_none()
    );
    assert_eq!(
        github_bot_identity(&json!({"login":"example[bot]","id":9}), &app, "example"),
        Some(json!({"name":"Example","email":"9+example[bot]@users.noreply.github.com"}))
    );
}

#[tokio::test]
async fn private_verification_uses_owner_token_and_returns_no_provider_body() {
    let (base_url, server) = start_verification_fixture().await;
    let account = gitlab_fixture_account(base_url);
    let result = verify(&account, ProviderHand::Gitlab).await.unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(
        result["default_commit_identity"]["email"],
        "fixture@example.test"
    );
    assert!(
        !result
            .to_string()
            .contains("provider-response-must-not-leak")
    );
    assert!(!result.to_string().contains("fixture-private-token"));
    server.abort();
}

#[test]
fn identity_projection_preserves_provider_defaults_without_fabrication() {
    let git = json!({"login":"fixture-user","id":42,"name":"Fixture User","email":null});
    assert_eq!(
        github_user_identity(&git),
        Some(json!({"name":"Fixture User","email":"42+fixture-user@users.noreply.github.com"}))
    );
    assert!(github_user_identity(&json!({"login":"fixture"})).is_none());
    let gl = json!({"username":"fixture","commit_email":"fixture@example.test"});
    assert_eq!(
        gitlab_user_identity(&gl),
        Some(json!({"name":"fixture","email":"fixture@example.test"}))
    );
    assert!(safe_identity("fixture", "bad email").is_none());
}
