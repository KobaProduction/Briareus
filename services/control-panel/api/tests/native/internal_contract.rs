//! Retired Panel-owned private account/policy routes remain unavailable.
use briareus_control_panel_api::{
    accounts::Accounts,
    crypto::CredentialCipher,
    database::Database,
    identity::ServiceToken,
    internal::{InternalState, router},
    policies::Policies,
};
use reqwest::{Client, StatusCode};

pub async fn exercise(db: Database) {
    let cipher = CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap();
    let service = ServiceToken::new("fixture-service-token").unwrap();
    let app = router(InternalState {
        accounts: Accounts::new(db.clone(), cipher.clone()),
        policies: Policies::new(db, cipher),
        skills: briareus_control_panel_api::skills::SkillsClient::new(&service).unwrap(),
        grafana_policy: briareus_control_panel_api::grafana_policy::GrafanaPolicyClient::new(
            &service,
        )
        .unwrap(),
        token: service,
        events: briareus_control_panel_api::events::Events::local(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = Client::builder().no_proxy().build().unwrap();
    for path in [
        "/internal/accounts",
        "/internal/accounts/fixture/resolve?provider=github",
        "/internal/accounts/github/authenticated-reader",
        "/internal/runtime-settings/terminal",
        "/internal/runtime-settings/github",
        "/internal/runtime-settings/gitlab",
        "/internal/runtime-settings/grafana",
        "/internal/runtime-settings/signoz",
        "/internal/runtime-settings/browser",
        "/internal/runtime-settings/browser-launcher",
        "/internal/events/batch",
    ] {
        let response = http
            .get(format!("{base}{path}"))
            .bearer_auth("fixture-service-token")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let response = http
        .get(format!("{base}/internal/skills/sources"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["cache-control"], "no-store");
    task.abort();
}
