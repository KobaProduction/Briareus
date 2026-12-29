use super::*;

async fn assert_retired_private_routes_absent(f: &Fixture) {
    for old in [
        "/internal/accounts/renamed/resolve?provider=github",
        "/internal/runtime-settings/github?include_commit_identity=true&account_id=renamed",
    ] {
        let response = f
            .http
            .get(format!("{}{old}", f.base))
            .bearer_auth(SERVICE)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{old}");
    }
}

fn grafana_update_from(snapshot: &serde_json::Value) -> serde_json::Value {
    json!({
        "enabled_categories":snapshot["enabled_categories"],
        "default_write_permission":snapshot["default_write_permission"],
        "inline_approval_enabled":snapshot["inline_approval_enabled"],
        "inline_approval_minutes":snapshot["inline_approval_minutes"],
        "write_permissions":snapshot["write_permissions"],
        "disabled_tools":snapshot["disabled_tools"],
        "revision":snapshot["revision"]
    })
}

async fn grafana_set_mode(f: &Fixture, previous: &Value, mode: &str) -> Value {
    let mut update = grafana_update_from(previous);
    update["default_write_permission"] = json!(mode);
    f.mutate(
        reqwest::Method::PUT,
        "/settings/grafana",
        update,
        StatusCode::OK,
    )
    .await
}

async fn assert_grafana_ask_mode(f: &Fixture) -> Value {
    let initial = f.get("/settings/grafana").await;
    let interactive = grafana_set_mode(f, &initial, "ask").await;
    assert_eq!(interactive["default_write_permission"], "ask");
    assert_eq!(interactive["published_tools"].as_array().unwrap().len(), 35);
    assert_eq!(interactive["effective_tools"].as_array().unwrap().len(), 26);
    interactive
}

async fn assert_grafana_allow_mode(f: &Fixture, previous: &Value) -> Value {
    let automatic = grafana_set_mode(f, previous, "allow").await;
    assert_eq!(automatic["default_write_permission"], "allow");
    assert_eq!(automatic["published_tools"], automatic["effective_tools"]);
    automatic
}

async fn assert_grafana_granular_mode(f: &Fixture, previous: &Value) -> Value {
    let mut update = grafana_update_from(previous);
    update["default_write_permission"] = json!("deny");
    update["write_permissions"] = json!({
        "grafana_update_dashboard":"ask", "grafana_create_folder":"allow",
        "grafana_alerting_rules_write":"deny"
    });
    let overrides = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/grafana",
            update,
            StatusCode::OK,
        )
        .await;
    assert_eq!(overrides["published_tools"].as_array().unwrap().len(), 35);
    assert_grafana_granular_exposure(&overrides);
    overrides
}

fn assert_grafana_granular_exposure(overrides: &Value) {
    let tools = overrides["effective_tools"].as_array().unwrap();
    assert!(tools.iter().any(|name| name == "grafana_create_folder"));
    assert!(!tools.iter().any(|name| name == "grafana_update_dashboard"));
    assert_eq!(
        overrides["write_permissions"]["grafana_update_dashboard"],
        "ask"
    );
}

async fn verify_grafana_write_modes(f: &Fixture) -> Value {
    let interactive = assert_grafana_ask_mode(f).await;
    let automatic = assert_grafana_allow_mode(f, &interactive).await;
    assert_grafana_granular_mode(f, &automatic).await
}

async fn reject_grafana_payload(f: &Fixture, payload: Value) {
    f.mutate(
        reqwest::Method::PUT,
        "/settings/grafana",
        payload,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
}

async fn verify_grafana_strict_rejections(f: &Fixture, current: &Value) {
    // The full current contract is mandatory. Retired and partial writes fail.
    let mut retired = grafana_update_from(current);
    retired["writes_enabled"] = json!(true);
    reject_grafana_payload(f, retired).await;
    let mut partial = grafana_update_from(current);
    partial.as_object_mut().unwrap().remove("disabled_tools");
    reject_grafana_payload(f, partial).await;
    let mut invalid = grafana_update_from(current);
    invalid["write_permissions"] = json!({"grafana_query_prometheus":"allow"});
    reject_grafana_payload(f, invalid).await;
    assert_eq!(
        f.get("/settings/grafana").await["revision"],
        current["revision"]
    );
}

async fn verify_grafana_write_policy(f: &Fixture) {
    let current = verify_grafana_write_modes(f).await;
    verify_grafana_strict_rejections(f, &current).await;
}

async fn assert_grafana_revision_rejected(f: &Fixture, request: Value) {
    f.mutate(
        reqwest::Method::PUT,
        "/settings/grafana",
        request,
        StatusCode::CONFLICT,
    )
    .await;
}

async fn restrict_grafana_inventory(f: &Fixture, initial: &Value) -> Value {
    let mut disable = grafana_update_from(initial);
    disable["enabled_categories"] = json!(["SQL"]);
    disable["disabled_tools"] = json!(["grafana_query_sql"]);
    let after = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/grafana",
            disable.clone(),
            StatusCode::OK,
        )
        .await;
    assert_eq!(after["revision"], initial["revision"].as_i64().unwrap() + 1);
    assert_grafana_revision_rejected(f, disable).await;
    after
}

fn assert_grafana_sql_tool_is_disabled(saved: &Value) {
    assert_eq!(saved["disabled_tools"], json!(["grafana_query_sql"]));
    assert!(
        !saved["effective_tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool == "grafana_query_sql")
    );
}

async fn update_grafana_inline_approval(f: &Fixture, previous: &Value) -> Value {
    let mut request = grafana_update_from(previous);
    request["inline_approval_minutes"] = json!(30);
    let saved = f
        .mutate(
            reqwest::Method::PUT,
            "/settings/grafana",
            request,
            StatusCode::OK,
        )
        .await;
    assert_grafana_sql_tool_is_disabled(&saved);
    saved
}

async fn reject_unknown_grafana_inventory(f: &Fixture, saved: &Value) {
    for (field, invalid_value) in [
        ("disabled_tools", json!(["unknown"])),
        ("enabled_categories", json!(["unknown"])),
    ] {
        let mut request = grafana_update_from(saved);
        request[field] = invalid_value;
        f.mutate(
            reqwest::Method::PUT,
            "/settings/grafana",
            request,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
}

async fn restore_grafana_inventory(f: &Fixture, initial: &Value, saved: &Value) {
    // Restore the original core module catalog before exercising writes.
    let mut restore = grafana_update_from(saved);
    restore["enabled_categories"] = initial["enabled_categories"].clone();
    restore["disabled_tools"] = json!([]);
    f.mutate(
        reqwest::Method::PUT,
        "/settings/grafana",
        restore,
        StatusCode::OK,
    )
    .await;
}

async fn verify_grafana_admin_policy(f: &Fixture) {
    let initial = f.get("/settings/grafana").await;
    assert_eq!(initial["available_tools"].as_array().unwrap().len(), 149);
    assert_eq!(initial["effective_tools"].as_array().unwrap().len(), 26);
    let restricted = restrict_grafana_inventory(f, &initial).await;
    let saved = update_grafana_inline_approval(f, &restricted).await;
    reject_unknown_grafana_inventory(f, &saved).await;
    restore_grafana_inventory(f, &initial, &saved).await;
    verify_grafana_write_policy(f).await;
}

async fn assert_forged_cookie_is_not_identity(f: &Fixture) {
    let response = f
        .http
        .get(format!("{}{API}/dashboard", f.base))
        .header("cookie", "session=forged")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn assert_denied_bearer_is_not_identity(f: &Fixture) {
    let response = f
        .http
        .get(format!("{}{API}/identity", f.base))
        .bearer_auth("denied")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

async fn verify_panel_identity(f: &Fixture) {
    assert_forged_cookie_is_not_identity(f).await;
    assert_denied_bearer_is_not_identity(f).await;
    assert_eq!(
        f.get("/identity").await,
        json!({"authenticated":true,"username":"Fixture User","subject":"fixture-sub"})
    );
    assert_eq!(f.get("/bootstrap").await["node"]["id"], "fixture-node");
}

fn github_account_create_payload() -> Value {
    json!({"provider":"github","auth_type":"github_token",
        "alias":"Fixture","credential":"fixture-secret"})
}

async fn assert_external_bearer_cannot_create_account(f: &Fixture, payload: &Value) {
    let response = f
        .http
        .post(format!("{}{API}/accounts", f.base))
        .bearer_auth(TOKEN)
        .json(payload)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

async fn create_fixture_github_account(f: &Fixture, payload: &Value) -> Value {
    assert_external_bearer_cannot_create_account(f, payload).await;
    let account = f
        .mutate(
            reqwest::Method::POST,
            "/accounts",
            payload.clone(),
            StatusCode::CREATED,
        )
        .await;
    assert!(account.get("credential").is_none());
    assert_eq!(f.get("/accounts").await["count"], 1);
    account
}

fn github_identity_change(payload: &Value, account: &Value) -> (Value, Value) {
    let mut change = payload.clone();
    change["alias"] = json!("renamed");
    change["credential"] = json!("");
    let identity = json!({"name":"Fixture User","email":"commit@example.test"});
    change["commit_identity"] = identity.clone();
    change["expected_updated_at"] = account["updated_at"].clone();
    (change, identity)
}

async fn assert_unchanged_credential_and_identity(f: &Fixture, identity: &Value) {
    // No browser/admin credential read: local disposable storage only.
    let resolved = f
        .admin
        .core
        .accounts
        .resolve(crate::accounts::Provider::Github, "renamed")
        .await
        .unwrap();
    assert_eq!(resolved.credential.as_str(), "fixture-secret");
    assert_eq!(
        serde_json::to_value(resolved.account.commit_identity).unwrap(),
        *identity
    );
}

async fn update_fixture_github_account(f: &Fixture, payload: &Value, account: &Value) -> String {
    let (change, identity) = github_identity_change(payload, account);
    let path = format!("/accounts/github/{}", account["id"].as_str().unwrap());
    let saved = f
        .mutate(reqwest::Method::PUT, &path, change.clone(), StatusCode::OK)
        .await;
    assert_eq!(saved["alias"], "renamed");
    assert_eq!(saved["commit_identity"], identity);
    f.mutate(reqwest::Method::PUT, &path, change, StatusCode::CONFLICT)
        .await;
    assert_unchanged_credential_and_identity(f, &identity).await;
    path
}

async fn verify_panel_identity_and_accounts(f: &Fixture) {
    verify_panel_identity(f).await;
    let payload = github_account_create_payload();
    let account = create_fixture_github_account(f, &payload).await;
    let path = update_fixture_github_account(f, &payload, &account).await;
    assert_retired_private_routes_absent(f).await;
    f.mutate(reqwest::Method::DELETE, &path, json!({}), StatusCode::OK)
        .await;
    assert_eq!(f.get("/accounts").await["count"], 0);
}

fn configured_git_identity() -> Value {
    json!({"name":"Fixture Agent","email":"agent@example.test"})
}

fn general_settings_change(settings: &Value, configured: &Value) -> Value {
    json!({
        "expected_revision":settings["revision"],
        "reverse_idle_timeout_seconds":300.0,
        "browser_external_enabled":true,
        "browser_external_mcp_url":"https://example.test/mcp",
        "browser_extension_token":"fixture-browser-token",
        "browser_auto_disconnect_enabled":true,
        "browser_idle_timeout_seconds":720,
        "browser_profile_dir_name":"Profile A",
        "github_commit_identity":configured
    })
}

fn assert_saved_general_settings(saved: &Value, initial: &Value, configured: &Value) {
    assert_eq!(saved["browser"]["extension_token_configured"], true);
    assert_eq!(saved["github"]["commit_identity"], *configured);
    assert_eq!(
        saved["gitlab"]["commit_identity"],
        initial["gitlab"]["commit_identity"]
    );
}

async fn configure_general_settings(f: &Fixture, settings: &Value, configured: &Value) -> Value {
    let payload = general_settings_change(settings, configured);
    let updated = f
        .mutate(
            reqwest::Method::PUT,
            "/settings",
            payload.clone(),
            StatusCode::OK,
        )
        .await;
    assert_saved_general_settings(&updated, settings, configured);
    f.mutate(
        reqwest::Method::PUT,
        "/settings",
        payload,
        StatusCode::CONFLICT,
    )
    .await;
    updated
}

async fn verify_partial_settings_preservation(
    f: &Fixture,
    updated: &Value,
    configured: &Value,
) -> Value {
    let partial = f
        .mutate(
            reqwest::Method::PUT,
            "/settings",
            json!({
                "expected_revision":updated["revision"],
                "reverse_idle_timeout_seconds":300.0,"browser_external_enabled":false
            }),
            StatusCode::OK,
        )
        .await;
    assert_eq!(partial["browser"]["external_enabled"], false);
    assert_eq!(partial["browser"]["auto_disconnect_enabled"], true);
    assert_eq!(partial["browser"]["idle_timeout_seconds"], 720);
    assert_eq!(partial["browser"]["profile_dir_name"], "Profile A");
    assert_eq!(partial["github"]["commit_identity"], *configured);
    partial
}

async fn reject_invalid_settings_identity(f: &Fixture, partial: &Value) {
    f.mutate(
        reqwest::Method::PUT,
        "/settings",
        json!({
            "expected_revision":partial["revision"],"reverse_idle_timeout_seconds":300.0,
            "github_commit_identity":{"name":"Invalid","email":""}
        }),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(f.get("/settings").await["revision"], partial["revision"]);
}

async fn reset_general_settings_identity(f: &Fixture, partial: &Value) {
    let reset = f
        .mutate(
            reqwest::Method::PUT,
            "/settings",
            json!({
                "expected_revision":partial["revision"],"reverse_idle_timeout_seconds":300.0,
                "github_commit_identity":{"name":"","email":""}
            }),
            StatusCode::OK,
        )
        .await;
    assert_eq!(
        reset["github"]["commit_identity"],
        json!({"name":"","email":""})
    );
}

async fn verify_general_admin_settings(f: &Fixture) {
    let settings = f.get("/settings").await;
    let empty = json!({"name":"","email":""});
    assert_eq!(settings["github"]["commit_identity"], empty);
    assert_eq!(settings["gitlab"]["commit_identity"], empty);
    let configured = configured_git_identity();
    let updated = configure_general_settings(f, &settings, &configured).await;
    let partial = verify_partial_settings_preservation(f, &updated, &configured).await;
    reject_invalid_settings_identity(f, &partial).await;
    reset_general_settings_identity(f, &partial).await;
}

#[tokio::test]
async fn admin_accounts_settings_audit_and_identity() {
    let f = Fixture::start().await;
    verify_panel_identity_and_accounts(&f).await;
    verify_grafana_admin_policy(&f).await;
    verify_general_admin_settings(&f).await;
    retired_calls_routes_are_unavailable(&f).await;
    assert!(f.get("/dashboard").await.get("calls").is_none());
    let focused = f.get("/dashboard/workspace").await;
    assert!(focused.get("workspace").is_some());
    assert!(focused.get("workspace_meta").is_some());
    assert!(focused.get("accounts").is_none());
    assert!(focused.get("analysis").is_none());
    assert!(focused.get("calls").is_none());
    let telemetry=f.mutate(reqwest::Method::POST,"/telemetry",json!({"events":[{"id":"fixture","name":"event","level":"info","occurredAt":"2026-01-01T00:00:00Z","route":"/test","attributes":{"password":"secret"}}]}),StatusCode::OK).await;
    assert_eq!(telemetry["accepted"], 1);
    f.db.close().await;
}
