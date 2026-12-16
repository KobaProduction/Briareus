//! Retired Panel-owned private account/policy routes remain unavailable.
//! Skills Manager's read proxy requires the existing internal service credential.
use briareus_control_panel_api::{
    accounts::Accounts,
    crypto::CredentialCipher,
    database::Database,
    identity::ServiceToken,
    internal::{InternalState, router},
    policies::Policies,
};
use reqwest::{Client, StatusCode};

const SERVICE: &str = "fixture-service-token";
const RETIRED_PATHS: &[&str] = &[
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
];

fn internal_state(db: Database) -> InternalState {
    let cipher = CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap();
    let service = ServiceToken::new(SERVICE).unwrap();
    InternalState {
        accounts: Accounts::new(db.clone(), cipher.clone()),
        policies: Policies::new(db, cipher),
        skills: briareus_control_panel_api::skills::SkillsClient::new(&service).unwrap(),
        grafana_policy: briareus_control_panel_api::grafana_policy::GrafanaPolicyClient::new(
            &service,
        )
        .unwrap(),
        token: service,
        events: briareus_control_panel_api::events::Events::local(),
    }
}

async fn serve_internal_router(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, task)
}

async fn assert_retired_internal_routes(http: &Client, base: &str) {
    for path in RETIRED_PATHS {
        let response = http
            .get(format!("{base}{path}"))
            .bearer_auth(SERVICE)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

async fn assert_skills_reader_is_private(http: &Client, base: &str) {
    let response = http
        .get(format!("{base}/internal/skills/sources"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["cache-control"], "no-store");
}

pub async fn exercise(db: Database) {
    let (base, task) = serve_internal_router(router(internal_state(db))).await;
    let http = Client::builder().no_proxy().build().unwrap();
    assert_retired_internal_routes(&http, &base).await;
    assert_skills_reader_is_private(&http, &base).await;
    task.abort();
}
