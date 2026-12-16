//! Public GitHub webhook admission for individually configured Skills Manager sources.
//! The operator configures only the source branch and signing secret through the
//! authenticated Panel proxy. All state, verification and execution belong to
//! the Hand; no Control Panel is consulted at runtime.
use crate::sync_telemetry::SyncTelemetry;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use briareus_skills_registry::webhook_queue::WebhookDelivery;
use briareus_skills_registry::{
    SkillError, SkillStore, git_commit, slug,
    webhook_config::{WebhookCrypto, WebhookPublic},
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::sync::Notify;

const MAX_BODY_BYTES: usize = 256 * 1024;

#[derive(Clone)]
struct WebhookState {
    store: SkillStore,
    crypto: WebhookCrypto,
    notify: Arc<Notify>,
    telemetry: SyncTelemetry,
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}
#[derive(Deserialize)]
struct RepositoryEvent {
    repository: Repository,
}
#[derive(Deserialize)]
struct PushEvent {
    repository: Repository,
    #[serde(rename = "ref")]
    branch_ref: String,
    after: String,
    #[serde(default)]
    deleted: bool,
}

fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

fn decoded_signature(signature: &str) -> Option<[u8; 32]> {
    let hex = signature.strip_prefix("sha256=")?;
    if hex.len() != 64 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut digest = [0u8; 32];
    for (index, pair) in hex.as_bytes().chunks_exact(2).enumerate() {
        let digit = |c: u8| -> Option<u8> {
            match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            }
        };
        digest[index] = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    Some(digest)
}

fn signature_valid(secret: &str, body: &[u8], signature: &str) -> bool {
    let Some(digest) = decoded_signature(signature) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&digest).is_ok()
}

fn eligible<'a>(event: &'a PushEvent, config: &WebhookPublic) -> Option<(i64, &'a str)> {
    if event.deleted
        || event.repository.full_name != config.repository
        || event.branch_ref != format!("refs/heads/{}", config.branch)
        || !git_commit(&event.after)
        || event.after.bytes().all(|c| c == b'0')
    {
        return None;
    }
    // GitHub delivery UUID is the deduplication key. The integer column is a
    // stable, positive marker derived from the push commit (legacy inbox schema).
    let marker = i64::from_str_radix(&event.after[..15], 16).ok()?.max(1);
    Some((marker, &event.after))
}

#[derive(Serialize)]
struct WebhookFailure {
    code: &'static str,
    message: &'static str,
}

fn rejected(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (status, Json(WebhookFailure { code, message })).into_response()
}

async fn load_webhook_config(
    state: &WebhookState,
    source: &str,
) -> Result<WebhookPublic, Response> {
    match state.store.webhook_info(source, &state.crypto).await {
        Ok(config) => Ok(config),
        Err(SkillError::NotFound | SkillError::InvalidSource) => Err(rejected(
            StatusCode::NOT_FOUND,
            "webhook_source_not_found",
            "The requested Skills Manager source does not exist.",
        )),
        Err(_) => Err(rejected(
            StatusCode::SERVICE_UNAVAILABLE,
            "webhook_registry_unavailable",
            "Skills Manager cannot read the webhook source configuration.",
        )),
    }
}

fn validate_webhook_secret_state(config: &WebhookPublic) -> Result<(), Response> {
    if config.needs_rekey {
        return Err(rejected(
            StatusCode::SERVICE_UNAVAILABLE,
            "webhook_secret_unreadable",
            "The saved signing secret cannot be decrypted; replace it in Skills Manager.",
        ));
    }
    if !config.configured {
        return Err(rejected(
            StatusCode::CONFLICT,
            "webhook_secret_not_configured",
            "Save a GitHub signing secret in Skills Manager Library settings before testing this webhook.",
        ));
    }
    Ok(())
}

async fn load_signing_secret(
    state: &WebhookState,
    source: &str,
) -> Result<zeroize::Zeroizing<String>, Response> {
    match state.store.webhook_secret(source, &state.crypto).await {
        Ok(Some(secret)) => Ok(secret),
        _ => Err(rejected(
            StatusCode::SERVICE_UNAVAILABLE,
            "webhook_secret_unavailable",
            "Skills Manager cannot access the saved webhook signing secret.",
        )),
    }
}

async fn verified_source(
    state: &WebhookState,
    source: &str,
    body: &[u8],
    signature: &str,
) -> Result<WebhookPublic, Response> {
    let config = load_webhook_config(state, source).await?;
    validate_webhook_secret_state(&config)?;
    let secret = load_signing_secret(state, source).await?;
    if !signature_valid(&secret, body, signature) {
        return Err(rejected(
            StatusCode::UNAUTHORIZED,
            "webhook_signature_invalid",
            "GitHub's SHA-256 signature does not match the saved webhook signing secret.",
        ));
    }
    Ok(config)
}

fn respond_ping(body: &[u8], config: &WebhookPublic) -> Response {
    let Ok(payload) = serde_json::from_slice::<RepositoryEvent>(body) else {
        return rejected(
            StatusCode::BAD_REQUEST,
            "webhook_payload_invalid",
            "GitHub ping must include a repository full_name.",
        );
    };
    if payload.repository.full_name == config.repository {
        StatusCode::OK.into_response()
    } else {
        rejected(
            StatusCode::CONFLICT,
            "webhook_repository_mismatch",
            "This GitHub webhook belongs to a different repository than the selected skill source.",
        )
    }
}

fn validate_push_admission(config: &WebhookPublic) -> Result<(), Response> {
    if config.enabled {
        return Ok(());
    }
    let (code, message) = if config.auto_update_enabled {
        (
            "webhook_source_not_ready",
            "Automatic updates are requested, but the library is not enabled with an approved unedited revision.",
        )
    } else {
        (
            "webhook_auto_update_disabled",
            "Automatic updates are disabled in Skills Manager Library settings.",
        )
    };
    Err(rejected(StatusCode::CONFLICT, code, message))
}

fn parse_push_event(body: &[u8]) -> Result<PushEvent, Response> {
    serde_json::from_slice(body).map_err(|_| {
        rejected(
            StatusCode::BAD_REQUEST,
            "webhook_payload_invalid",
            "GitHub push payload must include repository, branch ref and commit SHA.",
        )
    })
}

fn queue_error_response(error: SkillError) -> Response {
    match error {
        SkillError::Limit => rejected(
            StatusCode::TOO_MANY_REQUESTS,
            "webhook_queue_full",
            "The webhook update queue is full; GitHub may redeliver the push.",
        ),
        SkillError::Integrity | SkillError::InvalidSource => rejected(
            StatusCode::CONFLICT,
            "webhook_delivery_conflict",
            "Webhook source or delivery state changed before it could be queued.",
        ),
        _ => rejected(
            StatusCode::SERVICE_UNAVAILABLE,
            "webhook_queue_unavailable",
            "Skills Manager could not persist the webhook delivery.",
        ),
    }
}

fn queue_push_result(state: &WebhookState, result: Result<bool, SkillError>) -> Response {
    if result.is_ok() {
        state.notify.notify_one();
        return StatusCode::ACCEPTED.into_response();
    }
    queue_error_response(result.unwrap_err())
}

async fn enqueue_push(
    state: &WebhookState,
    delivery: &str,
    event: &PushEvent,
    config: &WebhookPublic,
) -> Response {
    let Some((run_id, sha)) = eligible(event, config) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let result = state
        .store
        .enqueue_webhook(WebhookDelivery {
            delivery_id: delivery,
            source_id: &config.source,
            run_id,
            head_sha: sha,
            config_revision: config.revision,
        })
        .await;
    queue_push_result(state, result)
}

async fn respond_push(
    state: &WebhookState,
    delivery: &str,
    body: &[u8],
    config: &WebhookPublic,
) -> Response {
    if let Err(response) = validate_push_admission(config) {
        return response;
    }
    let event = match parse_push_event(body) {
        Ok(event) => event,
        Err(response) => return response,
    };
    enqueue_push(state, delivery, &event, config).await
}

async fn receive(
    State(state): State<WebhookState>,
    Path(source): Path<String>,
    request: Request<Body>,
) -> Response {
    let started = Instant::now();
    let response = receive_verified(&state, &source, request).await;
    state
        .telemetry
        .webhook_admission(response.status().as_u16(), started.elapsed());
    response
}

struct WebhookHeaders {
    signature: String,
    event: String,
    delivery: String,
}

fn validate_webhook_path(source: &str, request: &Request<Body>) -> Result<(), Response> {
    if slug(source) && request.uri().query().is_none() {
        return Ok(());
    }
    Err(rejected(
        StatusCode::BAD_REQUEST,
        "webhook_path_invalid",
        "Invalid webhook source path.",
    ))
}

struct HeaderSpec {
    name: &'static str,
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

const SIGNATURE_HEADER: HeaderSpec = HeaderSpec {
    name: "x-hub-signature-256",
    status: StatusCode::UNAUTHORIZED,
    code: "webhook_signature_missing",
    message: "A single X-Hub-Signature-256 header is required.",
};
const EVENT_HEADER: HeaderSpec = HeaderSpec {
    name: "x-github-event",
    status: StatusCode::BAD_REQUEST,
    code: "webhook_event_missing",
    message: "A single X-GitHub-Event header is required.",
};
const DELIVERY_HEADER: HeaderSpec = HeaderSpec {
    name: "x-github-delivery",
    status: StatusCode::BAD_REQUEST,
    code: "webhook_delivery_missing",
    message: "A single X-GitHub-Delivery header is required.",
};

fn required_header(headers: &HeaderMap, spec: HeaderSpec) -> Result<&str, Response> {
    one_header(headers, spec.name).ok_or_else(|| rejected(spec.status, spec.code, spec.message))
}

fn webhook_headers(headers: &HeaderMap) -> Result<WebhookHeaders, Response> {
    Ok(WebhookHeaders {
        signature: required_header(headers, SIGNATURE_HEADER)?.to_owned(),
        event: required_header(headers, EVENT_HEADER)?.to_owned(),
        delivery: required_header(headers, DELIVERY_HEADER)?.to_owned(),
    })
}

async fn webhook_body(request: Request<Body>) -> Result<axum::body::Bytes, Response> {
    to_bytes(request.into_body(), MAX_BODY_BYTES)
        .await
        .map_err(|_| {
            rejected(
                StatusCode::PAYLOAD_TOO_LARGE,
                "webhook_payload_too_large",
                "Webhook payload exceeds the configured size limit.",
            )
        })
}

async fn dispatch_webhook(
    state: &WebhookState,
    source: &str,
    headers: WebhookHeaders,
    body: &[u8],
) -> Response {
    let config = match verified_source(state, source, body, &headers.signature).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    match headers.event.as_str() {
        "ping" => respond_ping(body, &config),
        "push" => respond_push(state, &headers.delivery, body, &config).await,
        _ => StatusCode::NO_CONTENT.into_response(),
    }
}

async fn receive_verified(state: &WebhookState, source: &str, request: Request<Body>) -> Response {
    if let Err(response) = validate_webhook_path(source, &request) {
        return response;
    }
    let headers = match webhook_headers(request.headers()) {
        Ok(headers) => headers,
        Err(response) => return response,
    };
    let body = match webhook_body(request).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    dispatch_webhook(state, source, headers, &body).await
}

fn category(error: SkillError) -> &'static str {
    match error {
        SkillError::Limit => "revision_limit",
        SkillError::Disabled => "source_disabled",
        SkillError::InvalidSource | SkillError::Manifest | SkillError::Metadata => "invalid_source",
        SkillError::Conflict => "update_conflict",
        SkillError::Unavailable => "github_unavailable",
        _ => "registry_unavailable",
    }
}

struct JobOutcome {
    error: Option<&'static str>,
    attempted_sync: bool,
}

async fn sync_job(
    store: &SkillStore,
    job: &briareus_skills_registry::webhook_queue::WebhookJob,
    info: briareus_skills_registry::SourceInfo,
    config: WebhookPublic,
) -> JobOutcome {
    let error = store
        .sync_github_branch(&job.source_id, info.generation, &config.branch)
        .await
        .err()
        .map(category);
    JobOutcome {
        error,
        attempted_sync: true,
    }
}

fn job_outcome(error: &'static str) -> JobOutcome {
    JobOutcome {
        error: Some(error),
        attempted_sync: false,
    }
}

async fn process_job(
    store: &SkillStore,
    crypto: &WebhookCrypto,
    job: &briareus_skills_registry::webhook_queue::WebhookJob,
) -> JobOutcome {
    let info = store.info(&job.source_id).await;
    let config = store.webhook_info(&job.source_id, crypto).await;
    match (info, config) {
        (Ok(_), Ok(config)) if config.revision != job.config_revision => {
            job_outcome("configuration_changed")
        }
        (Ok(info), Ok(config)) if job_source_is_ready(&info, &config) => {
            sync_job(store, job, info, config).await
        }
        (Ok(_), Ok(_)) => job_outcome("source_disabled"),
        _ => job_outcome("registry_unavailable"),
    }
}

fn job_source_is_ready(
    info: &briareus_skills_registry::SourceInfo,
    config: &WebhookPublic,
) -> bool {
    config.enabled && info.source.repository == config.repository && info.settings.enabled
}

async fn execute_job(
    store: &SkillStore,
    crypto: &WebhookCrypto,
    job: &briareus_skills_registry::webhook_queue::WebhookJob,
    telemetry: &SyncTelemetry,
) {
    let outcome = process_job(store, crypto, job).await;
    report_job_error(telemetry, &outcome);
    finalize_job(store, job, outcome.error, telemetry).await;
}

fn report_job_error(telemetry: &SyncTelemetry, outcome: &JobOutcome) {
    if outcome.error.is_some() && !outcome.attempted_sync {
        telemetry.worker_error("webhook", "delivery_processing");
    }
}

async fn finalize_job(
    store: &SkillStore,
    job: &briareus_skills_registry::webhook_queue::WebhookJob,
    error: Option<&str>,
    telemetry: &SyncTelemetry,
) {
    if store.finish_webhook(job, error).await.is_err() {
        telemetry.worker_error("webhook", "delivery_finalize");
    }
}

async fn worker_iteration(
    store: &SkillStore,
    crypto: &WebhookCrypto,
    notify: &Notify,
    telemetry: &SyncTelemetry,
) {
    telemetry.worker_tick("webhook");
    match store.webhook_pending_count().await {
        Ok(count) => telemetry.webhook_queue(count),
        Err(_) => telemetry.worker_error("webhook", "queue_depth"),
    }
    match store.claim_webhook().await {
        Ok(Some(job)) => execute_job(store, crypto, &job, telemetry).await,
        Ok(None) => wait_for_delivery(notify).await,
        Err(_) => {
            telemetry.worker_error("webhook", "delivery_claim");
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    }
}

async fn wait_for_delivery(notify: &Notify) {
    tokio::select! {
        _ = notify.notified() => {},
        _ = tokio::time::sleep(Duration::from_secs(15)) => {},
    }
}

async fn worker(
    store: SkillStore,
    crypto: WebhookCrypto,
    notify: Arc<Notify>,
    telemetry: SyncTelemetry,
) {
    loop {
        worker_iteration(&store, &crypto, &notify, &telemetry).await;
    }
}

/// The owner database must be initialized before exposing the route.
/// A missing per-source configuration rejects the public call without a
/// fallback webhook secret or any Control Panel dependency.
pub fn router(
    store: SkillStore,
    service_token: &str,
    telemetry: SyncTelemetry,
) -> anyhow::Result<Router> {
    let crypto = WebhookCrypto::from_service_token(service_token)?;
    let notify = Arc::new(Notify::new());
    let state = WebhookState {
        store: store.clone(),
        crypto: crypto.clone(),
        notify: notify.clone(),
        telemetry: telemetry.clone(),
    };
    tokio::spawn(worker(store, crypto, notify, telemetry));
    Ok(Router::new()
        // The canonical public route shares the origin already shown for MCP
        // connections; a higher-priority edge path router targets this Hand.
        .route(
            "/knowledge/skills-manager/webhooks/github/{source}",
            post(receive),
        )
        .with_state(state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use briareus_skills_registry::{
        SourceKind, SourceSpec,
        database::{Database, DatabaseSettings},
        webhook_config::WebhookUpdate,
    };
    use tokio::task::JoinHandle;

    const SECRET: &str = "example-synthetic-webhook-secret-123456789";
    const TOKEN: &str = "fixture-service-token";

    struct WebhookFixture {
        db: Database,
        store: SkillStore,
        generation: u64,
        crypto: WebhookCrypto,
    }

    impl WebhookFixture {
        async fn start() -> Self {
            let db = test_database().await;
            let store = SkillStore::new(db.clone());
            let info = store.create(source_spec()).await.unwrap();
            let crypto = WebhookCrypto::from_service_token(TOKEN).unwrap();
            Self {
                db,
                store,
                generation: info.generation,
                crypto,
            }
        }

        fn state(&self) -> WebhookState {
            WebhookState {
                store: self.store.clone(),
                crypto: self.crypto.clone(),
                notify: Arc::new(Notify::new()),
                telemetry: SyncTelemetry::default(),
            }
        }

        async fn configure(
            &self,
            revision: i64,
            enabled: bool,
            secret: Option<&str>,
        ) -> WebhookPublic {
            self.store
                .set_webhook(
                    "fixture",
                    WebhookUpdate {
                        revision,
                        source_generation: self.generation,
                        enabled,
                        branch: "main".into(),
                        secret: secret.map(str::to_owned),
                    },
                    &self.crypto,
                )
                .await
                .unwrap()
        }

        async fn close(self) {
            self.db.close().await;
        }
    }

    async fn test_database() -> Database {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        db
    }

    fn source_spec() -> SourceSpec {
        SourceSpec {
            id: "fixture".into(),
            kind: SourceKind::Github,
            repository: "Example/Skills".into(),
            marketplace_root: String::new(),
        }
    }

    async fn start_http(app: Router) -> (reqwest::Client, String, JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (
            reqwest::Client::builder().no_proxy().build().unwrap(),
            url,
            server,
        )
    }

    fn signed_request(
        secret: &str,
        event: &str,
        body: &str,
        signature: Option<&str>,
    ) -> Request<Body> {
        let signature = signature.map(str::to_owned).unwrap_or_else(|| {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(body.as_bytes());
            format!("sha256={:x}", mac.finalize().into_bytes())
        });
        Request::builder()
            .method("POST")
            .uri("/knowledge/skills-manager/webhooks/github/fixture")
            .header("x-github-event", event)
            .header("x-github-delivery", "ec8cc10e-bd72-4e16-aa4b-7ec7948e0101")
            .header("x-hub-signature-256", signature)
            .body(Body::from(body.to_owned()))
            .unwrap()
    }

    async fn send_signed(
        state: &WebhookState,
        source: &str,
        event: &str,
        body: &str,
        secret: &str,
    ) -> Response {
        receive(
            State(state.clone()),
            Path(source.to_owned()),
            signed_request(secret, event, body, None),
        )
        .await
    }

    async fn failure_code(response: Response) -> String {
        let body = to_bytes(response.into_body(), MAX_BODY_BYTES)
            .await
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn assert_failure(response: Response, status: StatusCode, code: &str) {
        assert_eq!(response.status(), status);
        assert_eq!(failure_code(response).await, code);
    }

    fn ping_body() -> &'static str {
        r#"{"repository":{"full_name":"Example/Skills"}}"#
    }

    fn push_body() -> &'static str {
        r#"{"repository":{"full_name":"Example/Skills"},"ref":"refs/heads/main","after":"0123456789012345678901234567890123456789"}"#
    }

    async fn assert_public_route(client: &reqwest::Client, url: &str) {
        let path = "/knowledge/skills-manager/webhooks/github/ai-agent-workflow";
        let response = client.post(format!("{url}{path}")).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 401);
    }

    async fn assert_private_routes_hidden(client: &reqwest::Client, url: &str) {
        let private = client
            .get(format!("{url}/private/skills/sources"))
            .send()
            .await
            .unwrap();
        assert_eq!(private.status().as_u16(), 404);
        let old_alias = client
            .post(format!("{url}/webhooks/github/ai-agent-workflow"))
            .send()
            .await
            .unwrap();
        assert_eq!(old_alias.status().as_u16(), 404);
    }

    async fn assert_unconfigured_ping_and_unknown_source(fixture: &WebhookFixture) {
        let state = fixture.state();
        assert_failure(
            send_signed(&state, "fixture", "ping", ping_body(), SECRET).await,
            StatusCode::CONFLICT,
            "webhook_secret_not_configured",
        )
        .await;
        assert_failure(
            send_signed(&state, "missing", "ping", ping_body(), SECRET).await,
            StatusCode::NOT_FOUND,
            "webhook_source_not_found",
        )
        .await;
    }

    async fn assert_configured_ping_and_bad_signature(fixture: &WebhookFixture) {
        fixture.configure(0, false, Some(SECRET)).await;
        let state = fixture.state();
        assert_eq!(
            send_signed(&state, "fixture", "ping", ping_body(), SECRET)
                .await
                .status(),
            StatusCode::OK
        );
        let bad = signed_request(SECRET, "ping", ping_body(), Some("sha256=deadbeef"));
        assert_failure(
            receive(State(state), Path("fixture".into()), bad).await,
            StatusCode::UNAUTHORIZED,
            "webhook_signature_invalid",
        )
        .await;
    }

    async fn assert_disabled_and_unready_push(fixture: &WebhookFixture) {
        let state = fixture.state();
        assert_failure(
            send_signed(&state, "fixture", "push", push_body(), SECRET).await,
            StatusCode::CONFLICT,
            "webhook_auto_update_disabled",
        )
        .await;
        let requested = fixture.configure(1, true, None).await;
        assert!(requested.auto_update_enabled);
        assert!(!requested.enabled && !requested.ready);
        assert_failure(
            send_signed(&fixture.state(), "fixture", "push", push_body(), SECRET).await,
            StatusCode::CONFLICT,
            "webhook_source_not_ready",
        )
        .await;
        assert!(fixture.store.claim_webhook().await.unwrap().is_none());
    }

    fn push_config() -> WebhookPublic {
        WebhookPublic {
            source: "fixture".into(),
            repository: "Example/Skills".into(),
            revision: 1,
            configured: true,
            auto_update_enabled: true,
            enabled: true,
            ready: true,
            needs_rekey: false,
            branch: "main".into(),
            updated_at: 1,
            last_delivery_status: None,
            last_delivery_error: None,
            last_delivery_at: None,
        }
    }

    fn assert_ineligible(config: &WebhookPublic, payload: serde_json::Value) {
        let event: PushEvent = serde_json::from_value(payload).unwrap();
        assert!(eligible(&event, config).is_none());
    }

    #[tokio::test]
    async fn canonical_public_route_only_exposes_signed_webhook_admission() {
        let fixture = WebhookFixture::start().await;
        let app = super::router(fixture.store.clone(), TOKEN, SyncTelemetry::default()).unwrap();
        let (client, url, server) = start_http(app).await;
        assert_public_route(&client, &url).await;
        assert_private_routes_hidden(&client, &url).await;
        server.abort();
        fixture.close().await;
    }

    #[test]
    fn exact_hmac_and_signature_shape_are_required() {
        let body = b"{\"example\":true}";
        let mut mac = Hmac::<Sha256>::new_from_slice(b"fixture-test-secret").unwrap();
        mac.update(body);
        let valid = format!("sha256={:x}", mac.finalize().into_bytes());
        assert!(signature_valid("fixture-test-secret", body, &valid));
        assert!(!signature_valid("wrong-secret", body, &valid));
        assert!(!signature_valid("fixture-test-secret", b"changed", &valid));
        assert!(!signature_valid(
            "fixture-test-secret",
            body,
            "sha256=deadbeef"
        ));
        assert!(!signature_valid(
            "fixture-test-secret",
            body,
            "sha1=deadbeef"
        ));
    }

    #[tokio::test]
    async fn forged_delivery_never_enters_registry_inbox() {
        let fixture = WebhookFixture::start().await;
        fixture.configure(0, false, Some(SECRET)).await;
        let request = signed_request(SECRET, "push", "{}", Some("sha256=broken"));
        let response = receive(State(fixture.state()), Path("fixture".into()), request).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(fixture.store.claim_webhook().await.unwrap().is_none());
        fixture.close().await;
    }

    #[tokio::test]
    async fn signed_ping_acknowledges_configured_secret_even_when_updates_are_disabled() {
        let fixture = WebhookFixture::start().await;
        assert_unconfigured_ping_and_unknown_source(&fixture).await;
        assert_configured_ping_and_bad_signature(&fixture).await;
        assert_disabled_and_unready_push(&fixture).await;
        fixture.close().await;
    }

    fn push_payload() -> serde_json::Value {
        serde_json::json!({
            "repository": {"full_name":"Example/Skills"},
            "ref": "refs/heads/main",
            "after": "0123456789012345678901234567890123456789",
            "deleted": false
        })
    }

    fn assert_eligible_payload(config: &WebhookPublic, payload: serde_json::Value) {
        let event: PushEvent = serde_json::from_value(payload).unwrap();
        assert_eq!(
            eligible(&event, config).unwrap().1,
            "0123456789012345678901234567890123456789"
        );
    }

    fn assert_ineligible_payloads(config: &WebhookPublic, base: serde_json::Value) {
        let mut wrong_repo = base.clone();
        wrong_repo["repository"]["full_name"] = "SomebodyElse/Skills".into();
        let mut wrong_ref = base.clone();
        wrong_ref["ref"] = "refs/heads/another".into();
        let mut deleted = base.clone();
        deleted["deleted"] = true.into();
        let mut zero_sha = base;
        zero_sha["after"] = "0000000000000000000000000000000000000000".into();
        for payload in [wrong_repo, wrong_ref, deleted, zero_sha] {
            assert_ineligible(config, payload);
        }
    }

    #[test]
    fn signed_push_uses_configured_library_and_branch_only() {
        let config = push_config();
        let base = push_payload();
        assert_eligible_payload(&config, base.clone());
        assert_ineligible_payloads(&config, base);
    }
}
