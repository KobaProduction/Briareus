use super::*;

#[tokio::test]
async fn waylane_policy_never_falls_back_to_panel_storage() {
    let fixture = Fixture::start().await;
    let path = "/accounts/waylane/65e506ed-32ea-4aad-928c-ceba997ab633/policy";
    let response = fixture
        .req(reqwest::Method::GET, path)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    fixture
        .mutate(
            reqwest::Method::PUT,
            path,
            json!({"expected_revision":1,"updated_at":"2026-01-03T00:00:00Z",
                 "nodes":{},"test":null,"devices":{}}),
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
}

#[tokio::test]
async fn waylane_policy_rejects_alias_selectors() {
    let fixture = Fixture::start().await;
    let invalid = fixture
        .req(reqwest::Method::GET, "/accounts/waylane/alias/policy")
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
}

fn known_gitlab_fixture_reply(token: &str) -> Option<(StatusCode, Value)> {
    match token {
        "expired-fixture-token" => Some((
            StatusCode::UNAUTHORIZED,
            json!({"error":"invalid_token","error_description":"Token is expired. You can either do re-authorization or token refresh.","detail":"fixture-body-marker"}),
        )),
        "revoked-fixture-token" => {
            Some((StatusCode::UNAUTHORIZED, json!({"error":"revoked_token"})))
        }
        "valid-fixture-token" => Some((
            StatusCode::OK,
            json!({"id":42,"username":"fixture","name":"Fixture","email":"fixture@example.test"}),
        )),
        _ => None,
    }
}

fn gitlab_fixture_reply(token: Option<&str>) -> (StatusCode, Value) {
    if let Some(known) = token.and_then(known_gitlab_fixture_reply) {
        return known;
    }
    if token == Some("denied-fixture-token") {
        return (
            StatusCode::FORBIDDEN,
            json!({"message":"fixture-body-marker"}),
        );
    }
    (
        StatusCode::UNAUTHORIZED,
        json!({"message":"401 Unauthorized"}),
    )
}

async fn gitlab_verification_fixture(headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let token = headers
        .get("private-token")
        .and_then(|header| header.to_str().ok());
    let (status, data) = gitlab_fixture_reply(token);
    (status, Json(data))
}

async fn start_gitlab_verification(f: &mut Fixture) -> String {
    let (origin, task) =
        serve(Router::new().route("/api/v4/user", get(gitlab_verification_fixture))).await;
    f.tasks.push(task);
    origin
}

async fn stored_gitlab_verification_case(f: &Fixture, origin: String) -> (String, Value) {
    let mut payload = json!({"provider":"gitlab","auth_type":"private_token",
        "alias":"verification-fixture","base_url":origin,"credential":"unknown-fixture-token"});
    let account = f
        .mutate(
            reqwest::Method::POST,
            "/accounts",
            payload.clone(),
            StatusCode::CREATED,
        )
        .await;
    let path = format!(
        "/accounts/gitlab/{}/verify",
        account["id"].as_str().unwrap()
    );
    payload["account_id"] = account["id"].clone();
    payload["draft_revision"] = json!("fixture:1");
    (path, payload)
}

async fn assert_stored_gitlab_rejection(f: &Fixture, path: &str) {
    let error = f
        .mutate(
            reqwest::Method::POST,
            path,
            json!({}),
            StatusCode::BAD_GATEWAY,
        )
        .await;
    assert_eq!(error["error"]["code"], "provider_token_rejected");
    assert_eq!(error["error"]["provider_status"], 401);
    assert_eq!(error["error"]["status"], 502);
}

async fn assert_gitlab_candidate_denial(
    f: &Fixture,
    payload: &mut Value,
    token: &str,
    code: &str,
    status: u16,
) {
    payload["credential"] = json!(token);
    let error = f
        .mutate(
            reqwest::Method::POST,
            "/accounts/verify-candidate",
            payload.clone(),
            StatusCode::BAD_GATEWAY,
        )
        .await;
    assert_eq!(error["error"]["code"], code);
    assert_eq!(error["error"]["provider_status"], status);
    assert!(!error.to_string().contains(token));
    assert!(!error.to_string().contains("fixture-body-marker"));
}

async fn assert_gitlab_candidate_denials(f: &Fixture, payload: &mut Value) {
    for (token, code, status) in [
        ("expired-fixture-token", "provider_token_expired", 401),
        ("revoked-fixture-token", "provider_token_revoked", 401),
        ("denied-fixture-token", "provider_permission_denied", 403),
    ] {
        assert_gitlab_candidate_denial(f, payload, token, code, status).await;
    }
}

async fn assert_valid_gitlab_candidate(f: &Fixture, mut payload: Value) {
    payload["credential"] = json!("valid-fixture-token");
    let result = f
        .mutate(
            reqwest::Method::POST,
            "/accounts/verify-candidate",
            payload,
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        result["default_commit_identity"],
        json!({"name":"Fixture","email":"fixture@example.test"})
    );
}

#[tokio::test]
async fn account_verification_preserves_provider_evidence_and_panel_identity() {
    let mut f = Fixture::start().await;
    let origin = start_gitlab_verification(&mut f).await;
    let (path, mut payload) = stored_gitlab_verification_case(&f, origin).await;
    assert_stored_gitlab_rejection(&f, &path).await;
    assert_gitlab_candidate_denials(&f, &mut payload).await;
    assert_valid_gitlab_candidate(&f, payload).await;
    assert_eq!(f.get("/identity").await["authenticated"], true);
    assert_stored_gitlab_rejection(&f, &path).await;
    assert_eq!(f.get("/accounts").await["count"], 1);
    f.db.close().await;
}

async fn fixture_signoz_account(f: &Fixture) -> crate::accounts::AccountPublic {
    f.admin
        .core
        .accounts
        .create(
            serde_json::from_value(json!({
                "alias":"signoz-fixture","provider":"signoz","auth_type":"signoz_api_key",
                "base_url":"https://signoz.example.test","credential":"synthetic-fixture-key"
            }))
            .unwrap(),
        )
        .await
        .unwrap()
}

async fn enable_signoz_grant(
    f: &Fixture,
    account: &crate::accounts::AccountPublic,
) -> (Value, Value) {
    let policy = f.get("/settings/signoz").await;
    assert_eq!(policy["grants"], json!([]));
    let grant = json!({"account_id":account.id,"account_revision":account.updated_at,
        "test_notifications_enabled":false});
    let enabled = json!({"grants":[grant],"revision":policy["revision"]});
    let saved = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/signoz",
            enabled.clone(),
            StatusCode::OK,
        )
        .await;
    assert_eq!(saved["grants"][0]["account_id"], account.id);
    assert_eq!(saved["grants"][0]["test_notifications_enabled"], false);
    (enabled, saved)
}

async fn assert_signoz_stale_changes(
    f: &Fixture,
    account: &crate::accounts::AccountPublic,
    enabled: Value,
    saved: &Value,
) {
    f.mutate(
        reqwest::Method::PUT,
        "/settings/signoz",
        enabled,
        StatusCode::CONFLICT,
    )
    .await;
    let stale = json!({"grants":[{"account_id":account.id,
        "account_revision":"obsolete","test_notifications_enabled":true}],
        "revision":saved["revision"]});
    f.mutate(
        reqwest::Method::PUT,
        "/settings/signoz",
        stale,
        StatusCode::CONFLICT,
    )
    .await;
}

async fn update_signoz_notification_delivery(
    f: &Fixture,
    account: &crate::accounts::AccountPublic,
    saved: &Value,
) -> Value {
    let delivery = json!({"grants":[{"account_id":account.id,
        "account_revision":account.updated_at,"test_notifications_enabled":true}],
        "revision":saved["revision"]});
    let saved = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/signoz",
            delivery,
            StatusCode::OK,
        )
        .await;
    assert_eq!(saved["grants"][0]["test_notifications_enabled"], true);
    saved
}

async fn revoke_signoz_grants(f: &Fixture, saved: &Value) {
    let revoked = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/signoz",
            json!({"grants":[],"revision":saved["revision"]}),
            StatusCode::OK,
        )
        .await;
    assert_eq!(revoked["grants"], json!([]));
    assert_eq!(f.get("/settings/signoz").await, revoked);
}

#[tokio::test]
async fn admin_signoz_policy_is_account_scoped_and_revision_checked() {
    let f = Fixture::start().await;
    let account = fixture_signoz_account(&f).await;
    let (enabled, saved) = enable_signoz_grant(&f, &account).await;
    assert_signoz_stale_changes(&f, &account, enabled, &saved).await;
    let saved = update_signoz_notification_delivery(&f, &account, &saved).await;
    revoke_signoz_grants(&f, &saved).await;
}
