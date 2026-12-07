use briareus_control_panel_api::{
    accounts::Accounts,
    audit::Audit,
    crypto::CredentialCipher,
    database::Database,
    identity::ServiceToken,
    internal::{InternalState, router},
    policies::Policies,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

pub async fn exercise(db: Database) {
    let cipher = CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap();
    let accounts = Accounts::new(db.clone(), cipher.clone());
    let policies = Policies::new(db.clone(), cipher);
    let audit = Audit::new(db.clone(), policies.clone());
    // Each contract shares a disposable database; normalize audit defaults.
    policies.set_audit(Default::default()).await.unwrap();
    use briareus_control_panel_api::policies::{CommitIdentity, GitPolicy, GitProvider};
    let configured = CommitIdentity {
        name: "Fixture Agent".into(),
        email: "agent@example.test".into(),
    };
    policies
        .set_git(
            GitProvider::Github,
            GitPolicy {
                commit_identity: configured.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let signoz = accounts
        .create(
            serde_json::from_value(json!({
                "alias":"signoz-policy-fixture","provider":"signoz",
                "auth_type":"signoz_api_key","base_url":"https://signoz.example.test",
                "credential":"synthetic-fixture-key"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let policy_owner = policies.clone();
    let app = router(InternalState {
        accounts,
        policies,
        audit,
        skills: briareus_control_panel_api::skills::SkillsClient::new(
            &ServiceToken::new("fixture-service-token").unwrap(),
        )
        .unwrap(),
        grafana_policy: briareus_control_panel_api::grafana_policy::GrafanaPolicyClient::new(
            &ServiceToken::new("fixture-service-token").unwrap(),
        )
        .unwrap(),
        token: ServiceToken::new("fixture-service-token").unwrap(),
        events: briareus_control_panel_api::events::Events::local(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = Client::builder().no_proxy().build().unwrap();
    let response = http
        .get(format!("{base}/internal/accounts"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let response = http
        .get(format!("{base}/internal/accounts"))
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = http
        .get(format!("{base}/internal/accounts"))
        .header("authorization", "Bearer fixture-service-token")
        .header("authorization", "Bearer fixture-service-token")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let get = |path: &str| {
        http.get(format!("{base}{path}"))
            .bearer_auth("fixture-service-token")
    };
    let policy_url = |revision: &str| {
        let mut url =
            reqwest::Url::parse(&format!("{base}/internal/runtime-settings/signoz")).unwrap();
        url.query_pairs_mut()
            .append_pair("account_id", &signoz.id)
            .append_pair("account_revision", revision);
        url
    };
    let signoz_get = |revision: &str| {
        http.get(policy_url(revision))
            .bearer_auth("fixture-service-token")
    };
    let response = http
        .get(policy_url(&signoz.updated_at))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let initial: Value = signoz_get(&signoz.updated_at)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial["writes_enabled"], false);
    assert_eq!(initial["test_notifications_enabled"], false);
    assert_eq!(initial["account_id"], signoz.id);
    let mut policy = policy_owner.signoz().await.unwrap();
    policy
        .grants
        .push(briareus_control_panel_api::policies::SignozGrant {
            account_id: signoz.id.clone(),
            account_revision: signoz.updated_at.clone(),
            test_notifications_enabled: false,
        });
    let mut saved = policy_owner.set_signoz(policy).await.unwrap();
    let granted: Value = signoz_get(&signoz.updated_at)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(granted["writes_enabled"], true);
    assert_eq!(granted["test_notifications_enabled"], false);
    let stale = signoz_get("obsolete").send().await.unwrap();
    assert_eq!(stale.status(), StatusCode::FORBIDDEN);
    saved.grants[0].test_notifications_enabled = true;
    saved = policy_owner.set_signoz(saved).await.unwrap();
    let delivery: Value = signoz_get(&signoz.updated_at)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(delivery["test_notifications_enabled"], true);
    saved.grants.clear();
    policy_owner.set_signoz(saved).await.unwrap();
    let revoked: Value = signoz_get(&signoz.updated_at)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(revoked["writes_enabled"], false);
    assert_eq!(revoked["test_notifications_enabled"], false);
    let response = http
        .put(format!(
            "{base}/internal/accounts/github/authenticated-reader"
        ))
        .bearer_auth("fixture-service-token")
        .json(&json!({"token":"first-fixture","login":"test"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let account: Value = response.json().await.unwrap();
    assert_eq!(account["alias"], "authenticated");
    assert_eq!(account["synced"], true);
    assert!(account.get("credential").is_none());
    let response = get("/internal/accounts/authenticated/resolve?provider=github")
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let resolved: Value = response.json().await.unwrap();
    assert_eq!(resolved["id"], account["id"]);
    assert_eq!(resolved["credential"], "first-fixture");
    let response = http
        .put(format!(
            "{base}/internal/accounts/github/authenticated-reader"
        ))
        .bearer_auth("fixture-service-token")
        .json(&json!({"token":"second-fixture","login":"test"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let updated: Value = response.json().await.unwrap();
    assert_eq!(updated["id"], account["id"]);
    let list: Value = get("/internal/accounts?provider=github")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["count"], 1);
    assert!(list["accounts"][0].get("credential").is_none());
    let resolved: Value = get("/internal/accounts/authenticated/resolve?provider=github")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved["credential"], "second-fixture");
    // The global legacy pair is configured above but the selected account
    // is automatic. It must not inherit the global pair at runtime.
    let scoped: Value = get(
        "/internal/runtime-settings/github?include_commit_identity=true&account_id=authenticated",
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(
        scoped["commit_identity"],
        json!({"name":"","email":"","account_id":account["id"]})
    );
    assert_eq!(get("/internal/runtime-settings/gitlab?include_commit_identity=true&account_id=authenticated").send().await.unwrap().status(),StatusCode::NOT_FOUND);

    assert_eq!(
        get("/internal/accounts/unknown/resolve?provider=github")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    for (name, field) in [
        ("terminal", "max_concurrent_processes"),
        ("github", "local_git_transport_enabled"),
        ("gitlab", "remote_source_mutations_enabled"),
        ("grafana", "revision"),
        ("browser", "extension_token_configured"),
        ("browser-launcher", "extension_token"),
    ] {
        let response = get(&format!("/internal/runtime-settings/{name}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        let value: Value = response.json().await.unwrap();
        assert!(value.get(field).is_some(), "{name}");
    }
    for provider in ["github", "gitlab"] {
        let legacy: Value = get(&format!("/internal/runtime-settings/{provider}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(legacy.as_object().unwrap().len(), 3);
        assert!(legacy.get("commit_identity").is_none());
        let extended: Value = get(&format!(
            "/internal/runtime-settings/{provider}?include_commit_identity=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(
            extended["commit_identity"],
            if provider == "github" {
                json!(configured)
            } else {
                json!({"name":"","email":""})
            }
        );
        let mut flags = extended;
        flags.as_object_mut().unwrap().remove("commit_identity");
        assert_eq!(flags, legacy);
    }
    assert_eq!(
        get("/internal/runtime-settings/mcp")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let event = json!({"module":"fixture","tool":"test","status":"success","duration_ms":0.5,"arguments_json":"{\"token\":\"not-for-storage\"}"});
    let response = http
        .post(format!("{base}/internal/events"))
        .bearer_auth("fixture-service-token")
        .json(&event)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let response = http
        .post(format!("{base}/internal/events/batch"))
        .bearer_auth("fixture-service-token")
        .json(&json!({"events":[event.clone(),event]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let recent: Value = get("/internal/events/recent?limit=100")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recent["count"], 3);
    assert!(!recent.to_string().contains("not-for-storage"));
    assert_eq!(
        get("/internal/events/recent?limit=0")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    task.abort();
}
