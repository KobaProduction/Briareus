use super::*;

async fn assert_missing_or_invalid_bearer(s: &HandoffScenario, token: Option<&str>) {
    let request = s.client.get(format!("{}/state", s.base));
    let request = if let Some(token) = token {
        request.bearer_auth(token)
    } else {
        request
    };
    assert_eq!(
        request.send().await.unwrap().status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
}

/// A single request with duplicated private authorization is never accepted.
fn duplicate_authorization_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    let value = "Bearer fixture-owner-service".parse().unwrap();
    headers.append("Authorization", value);
    headers.append(
        "Authorization",
        "Bearer fixture-owner-service".parse().unwrap(),
    );
    headers
}

async fn assert_duplicate_bearer_rejected(s: &HandoffScenario) {
    let response = s
        .client
        .get(format!("{}/state", s.base))
        .headers(duplicate_authorization_headers())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
}

async fn assert_untrusted_host_rejected(s: &HandoffScenario, host: Option<&str>) {
    let request = s
        .client
        .get(format!("{}/state", s.base))
        .bearer_auth("fixture-owner-service");
    let request = if let Some(host) = host {
        request.header(reqwest::header::HOST, host)
    } else {
        request
    };
    assert_eq!(
        request.send().await.unwrap().status(),
        reqwest::StatusCode::FORBIDDEN
    );
}

async fn assert_bearer_admission(s: &HandoffScenario) {
    assert_missing_or_invalid_bearer(s, None).await;
    assert_missing_or_invalid_bearer(s, Some("wrong-token")).await;
    assert_duplicate_bearer_rejected(s).await;
}

async fn assert_private_host_admission(s: &HandoffScenario) {
    assert_untrusted_host_rejected(s, None).await;
    assert_untrusted_host_rejected(s, Some("another-hand:8000")).await;
}

async fn assert_inactive_owner(s: &HandoffScenario) {
    let response = s
        .private(reqwest::Method::GET, "state")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let status: serde_json::Value = response.json().await.unwrap();
    assert_eq!(status["active"], false);
    assert_eq!(status["generation"], 0);
    assert_eq!(
        s.status(reqwest::Method::GET, "accounts", None).await,
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(matches!(
        s.store.resolve("missing").await,
        Err(ProviderAccountError::NotActive)
    ));
}

async fn assert_bounded_staging(s: &HandoffScenario) {
    let oversized = "fixture-secret".repeat(25_000);
    let response = s
        .private(reqwest::Method::POST, "stage")
        .json(&serde_json::json!({
            "public": account(ProviderHand::Coolify, "huge").public,
            "credential": oversized
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!response.text().await.unwrap().contains("fixture-secret"));
}

/// A malformed administrative payload is rejected before storing credentials.
async fn assert_malformed_stage_rejected(s: &HandoffScenario) {
    assert_eq!(
        s.status(
            reqwest::Method::POST,
            "stage",
            Some(serde_json::json!({"malformed":"body"}))
        )
        .await,
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );
}

async fn assert_http_staging(s: &HandoffScenario, first: &ImportAccount) {
    let response = s
        .private(reqwest::Method::POST, "stage")
        .json(&serde_json::json!({
            "public": first.public,
            "credential": first.credential.as_str(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.bytes().await.unwrap().is_empty());
    assert_malformed_stage_rejected(s).await;
}

async fn stage_replays_and_conflicts(s: &HandoffScenario, first: &ImportAccount) -> String {
    let owner = ProviderHand::Coolify;
    s.store.stage(account(owner, "fixture-two")).await.unwrap();
    let second = account(owner, "fixture-three");
    let second_id = second.public.id.clone();
    s.store.stage(first_with_id(first)).await.unwrap();
    s.store.stage(first_with_id(first)).await.unwrap();
    s.store.stage(second).await.unwrap();
    assert_eq!(
        s.store.stage(account(owner, &first.public.id)).await,
        Err(ProviderAccountError::Conflict)
    );
    let mut conflicting = first_with_id(first);
    conflicting.credential = Zeroizing::new("conflicting value".to_owned());
    assert_eq!(
        s.store.stage(conflicting).await,
        Err(ProviderAccountError::Conflict)
    );
    second_id
}

async fn stage_initial_accounts(s: &HandoffScenario) -> (ImportAccount, String) {
    let first = account(ProviderHand::Coolify, "fixture-one");
    assert_http_staging(s, &first).await;
    let second_id = stage_replays_and_conflicts(s, &first).await;
    (first, second_id)
}

async fn assert_staged_manifest(s: &HandoffScenario) -> (usize, String) {
    let (count, digest) = s.store.manifest().await.unwrap();
    let response = s
        .private(reqwest::Method::GET, "manifest")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let public: serde_json::Value = response.json().await.unwrap();
    assert_eq!(public["count"], count);
    assert_eq!(public["digest"], digest);
    assert!(!public.to_string().contains("credential"));
    assert_eq!(count, 3);
    assert_eq!(digest.len(), 64);
    (count, digest)
}

async fn assert_wrong_key_cannot_activate(s: &HandoffScenario, count: usize, digest: &str) {
    let store = ProviderAccountStore::new(s.pool.clone(), ProviderHand::Coolify, &s.wrong_key)
        .await
        .unwrap();
    assert_eq!(
        store.activate(count, digest).await,
        Err(ProviderAccountError::Credential)
    );
}

async fn assert_activation_rejects_bad_state(s: &HandoffScenario, count: usize, digest: &str) {
    assert_eq!(
        s.store.activate(count - 1, digest).await,
        Err(ProviderAccountError::Conflict)
    );
    assert_wrong_key_cannot_activate(s, count, digest).await;
    assert_eq!(
        s.status(
            reqwest::Method::POST,
            "activate",
            Some(serde_json::json!({"count": count-1, "digest":digest}))
        )
        .await,
        reqwest::StatusCode::CONFLICT
    );
}

async fn assert_public_account_projection(s: &HandoffScenario) {
    let response = s
        .private(reqwest::Method::GET, "accounts")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(!body.contains("disposable-provider-secret"));
    assert!(!body.contains("encrypted_credential"));
}

async fn assert_activation_replay_rejected(
    s: &HandoffScenario,
    first: &ImportAccount,
    count: usize,
    digest: &str,
) {
    assert_eq!(
        s.store.activate(count, digest).await,
        Err(ProviderAccountError::Conflict)
    );
    assert_eq!(
        s.store.stage(first_with_id(first)).await,
        Err(ProviderAccountError::Conflict)
    );
    assert_eq!(s.store.list().await.unwrap().len(), 3);
}

async fn activate_and_assert_public_state(
    s: &HandoffScenario,
    first: &ImportAccount,
    count: usize,
    digest: &str,
) {
    assert_eq!(
        s.status(
            reqwest::Method::POST,
            "activate",
            Some(serde_json::json!({"count":count,"digest":digest}))
        )
        .await,
        reqwest::StatusCode::NO_CONTENT
    );
    assert_public_account_projection(s).await;
    assert_activation_replay_rejected(s, first, count, digest).await;
}

async fn assert_active_http_state(s: &HandoffScenario) {
    let response = s
        .private(reqwest::Method::GET, "state")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["active"], true);
}

pub(super) async fn assert_complete_handoff(s: &HandoffScenario) -> (ImportAccount, String) {
    assert_bearer_admission(s).await;
    assert_private_host_admission(s).await;
    assert_inactive_owner(s).await;
    assert_bounded_staging(s).await;
    let (first, second_id) = stage_initial_accounts(s).await;
    let (count, digest) = assert_staged_manifest(s).await;
    assert_activation_rejects_bad_state(s, count, &digest).await;
    activate_and_assert_public_state(s, &first, count, &digest).await;
    assert_active_http_state(s).await;
    (first, second_id)
}
