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

async fn verified_source(
    state: &WebhookState,
    source: &str,
    body: &[u8],
    signature: &str,
) -> Result<WebhookPublic, Response> {
    let config = match state.store.webhook_info(source, &state.crypto).await {
        Ok(config) => config,
        Err(SkillError::NotFound | SkillError::InvalidSource) => {
            return Err(rejected(
                StatusCode::NOT_FOUND,
                "webhook_source_not_found",
                "The requested Skills Manager source does not exist.",
            ));
        }
        Err(_) => {
            return Err(rejected(
                StatusCode::SERVICE_UNAVAILABLE,
                "webhook_registry_unavailable",
                "Skills Manager cannot read the webhook source configuration.",
            ));
        }
    };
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
    let Ok(Some(secret)) = state.store.webhook_secret(source, &state.crypto).await else {
        return Err(rejected(
            StatusCode::SERVICE_UNAVAILABLE,
            "webhook_secret_unavailable",
            "Skills Manager cannot access the saved webhook signing secret.",
        ));
    };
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

async fn respond_push(
    state: &WebhookState,
    delivery: &str,
    body: &[u8],
    config: &WebhookPublic,
) -> Response {
    if !config.enabled {
        return if config.auto_update_enabled {
            rejected(
                StatusCode::CONFLICT,
                "webhook_source_not_ready",
                "Automatic updates are requested, but the library is not enabled with an approved unedited revision.",
            )
        } else {
            rejected(
                StatusCode::CONFLICT,
                "webhook_auto_update_disabled",
                "Automatic updates are disabled in Skills Manager Library settings.",
            )
        };
    }
    let Ok(event) = serde_json::from_slice::<PushEvent>(body) else {
        return rejected(
            StatusCode::BAD_REQUEST,
            "webhook_payload_invalid",
            "GitHub push payload must include repository, branch ref and commit SHA.",
        );
    };
    let Some((run_id, sha)) = eligible(&event, config) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    match state
        .store
        .enqueue_webhook(delivery, &config.source, run_id, sha, config.revision)
        .await
    {
        Ok(_) => {
            state.notify.notify_one();
            StatusCode::ACCEPTED.into_response()
        }
        Err(SkillError::Limit) => rejected(
            StatusCode::TOO_MANY_REQUESTS,
            "webhook_queue_full",
            "The webhook update queue is full; GitHub may redeliver the push.",
        ),
        Err(SkillError::Integrity | SkillError::InvalidSource) => rejected(
            StatusCode::CONFLICT,
            "webhook_delivery_conflict",
            "Webhook source or delivery state changed before it could be queued.",
        ),
        Err(_) => rejected(
            StatusCode::SERVICE_UNAVAILABLE,
            "webhook_queue_unavailable",
            "Skills Manager could not persist the webhook delivery.",
        ),
    }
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

async fn receive_verified(state: &WebhookState, source: &str, request: Request<Body>) -> Response {
    if !slug(source) || request.uri().query().is_some() {
        return rejected(
            StatusCode::BAD_REQUEST,
            "webhook_path_invalid",
            "Invalid webhook source path.",
        );
    }
    let headers = request.headers();
    let Some(signature) = one_header(headers, "x-hub-signature-256") else {
        return rejected(
            StatusCode::UNAUTHORIZED,
            "webhook_signature_missing",
            "A single X-Hub-Signature-256 header is required.",
        );
    };
    let Some(event_name) = one_header(headers, "x-github-event") else {
        return rejected(
            StatusCode::BAD_REQUEST,
            "webhook_event_missing",
            "A single X-GitHub-Event header is required.",
        );
    };
    let Some(delivery) = one_header(headers, "x-github-delivery") else {
        return rejected(
            StatusCode::BAD_REQUEST,
            "webhook_delivery_missing",
            "A single X-GitHub-Delivery header is required.",
        );
    };
    let signature = signature.to_owned();
    let event_name = event_name.to_owned();
    let delivery = delivery.to_owned();
    let Ok(body) = to_bytes(request.into_body(), MAX_BODY_BYTES).await else {
        return rejected(
            StatusCode::PAYLOAD_TOO_LARGE,
            "webhook_payload_too_large",
            "Webhook payload exceeds the configured size limit.",
        );
    };
    let config = match verified_source(state, source, &body, &signature).await {
        Ok(config) => config,
        Err(response) => return response,
    };
    match event_name.as_str() {
        "ping" => respond_ping(&body, &config),
        "push" => respond_push(state, &delivery, &body, &config).await,
        _ => StatusCode::NO_CONTENT.into_response(),
    }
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

async fn execute_job(
    store: &SkillStore,
    crypto: &WebhookCrypto,
    job: &briareus_skills_registry::webhook_queue::WebhookJob,
    telemetry: &SyncTelemetry,
) {
    let mut attempted_sync = false;
    let info = store.info(&job.source_id).await;
    let config = store.webhook_info(&job.source_id, crypto).await;
    let error = match (info, config) {
        (Ok(_), Ok(config)) if config.revision != job.config_revision => {
            Some("configuration_changed")
        }
        (Ok(info), Ok(config))
            if config.enabled
                && info.source.repository == config.repository
                && info.settings.enabled =>
        {
            attempted_sync = true;
            // Fixed, auditable non-human actor label, never an identity grant.
            store
                .sync_github_branch(&job.source_id, info.generation, &config.branch)
                .await
                .err()
                .map(category)
        }
        (Ok(_), Ok(_)) => Some("source_disabled"),
        _ => Some("registry_unavailable"),
    };
    if error.is_some() && !attempted_sync {
        telemetry.worker_error("webhook", "delivery_processing");
    }
    if store.finish_webhook(job, error).await.is_err() {
        telemetry.worker_error("webhook", "delivery_finalize");
    }
}

async fn worker(
    store: SkillStore,
    crypto: WebhookCrypto,
    notify: Arc<Notify>,
    telemetry: SyncTelemetry,
) {
    loop {
        telemetry.worker_tick("webhook");
        match store.webhook_pending_count().await {
            Ok(count) => telemetry.webhook_queue(count),
            Err(_) => telemetry.worker_error("webhook", "queue_depth"),
        }
        match store.claim_webhook().await {
            Ok(Some(job)) => execute_job(&store, &crypto, &job, &telemetry).await,
            Ok(None) => {
                tokio::select! {
                    _ = notify.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(15)) => {},
                }
            }
            Err(_) => {
                telemetry.worker_error("webhook", "delivery_claim");
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }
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
    use briareus_skills_registry::{
        SourceKind, SourceSpec,
        database::{Database, DatabaseSettings},
        webhook_config::WebhookUpdate,
    };

    async fn failure_code(response: Response) -> String {
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["code"].as_str().unwrap().into()
    }

    #[tokio::test]
    async fn canonical_public_route_only_exposes_signed_webhook_admission() {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        let store = SkillStore::new(db.clone());
        let router =
            super::router(store, "fixture-service-token", SyncTelemetry::default()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{address}");
        let signed_path = "/knowledge/skills-manager/webhooks/github/ai-agent-workflow";
        let result = client
            .post(format!("{url}{signed_path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status().as_u16(), 401);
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
        server.abort();
        db.close().await;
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
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        let store = SkillStore::new(db.clone());
        let info = store
            .create(SourceSpec {
                id: "fixture".into(),
                kind: SourceKind::Github,
                repository: "Example/Skills".into(),
                marketplace_root: String::new(),
            })
            .await
            .unwrap();
        let crypto =
            WebhookCrypto::from_service_token("synthetic-service-token-12345678901234567890")
                .unwrap();
        store
            .set_webhook(
                "fixture",
                WebhookUpdate {
                    revision: 0,
                    source_generation: info.generation,
                    enabled: false,
                    branch: "main".into(),
                    secret: Some("example-synthetic-webhook-secret-123456789".into()),
                },
                &crypto,
            )
            .await
            .unwrap();
        let state = WebhookState {
            store: store.clone(),
            crypto,
            notify: Arc::new(Notify::new()),
            telemetry: SyncTelemetry::default(),
        };
        let request = Request::builder()
            .method("POST")
            .uri("/webhooks/github/fixture")
            .header("x-github-event", "push")
            .header("x-github-delivery", "843ca217-72b4-4a59-af39-11e508a63421")
            .header("x-hub-signature-256", "sha256=broken")
            .body(Body::from("{}"))
            .unwrap();
        assert_eq!(
            receive(State(state), Path("fixture".into()), request)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(store.claim_webhook().await.unwrap().is_none());
        db.close().await;
    }

    #[tokio::test]
    async fn signed_ping_acknowledges_configured_secret_even_when_updates_are_disabled() {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        let store = SkillStore::new(db.clone());
        let info = store
            .create(SourceSpec {
                id: "fixture".into(),
                kind: SourceKind::Github,
                repository: "Example/Skills".into(),
                marketplace_root: String::new(),
            })
            .await
            .unwrap();
        let crypto = WebhookCrypto::from_service_token("fixture-service-token").unwrap();
        let state = WebhookState {
            store: store.clone(),
            crypto: crypto.clone(),
            notify: Arc::new(Notify::new()),
            telemetry: SyncTelemetry::default(),
        };
        let secret = "example-synthetic-webhook-secret-123456789";
        let signed = |event: &str, body: &str| {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(body.as_bytes());
            Request::builder()
                .method("POST")
                .uri("/knowledge/skills-manager/webhooks/github/fixture")
                .header("x-github-event", event)
                .header("x-github-delivery", "ec8cc10e-bd72-4e16-aa4b-7ec7948e0101")
                .header(
                    "x-hub-signature-256",
                    format!("sha256={:x}", mac.finalize().into_bytes()),
                )
                .body(Body::from(body.to_owned()))
                .unwrap()
        };
        let ping = r#"{"repository":{"full_name":"Example/Skills"}}"#;
        let unconfigured = receive(
            State(state.clone()),
            Path("fixture".into()),
            signed("ping", ping),
        )
        .await;
        assert_eq!(unconfigured.status(), StatusCode::CONFLICT);
        assert_eq!(
            failure_code(unconfigured).await,
            "webhook_secret_not_configured"
        );
        let unknown = receive(
            State(state.clone()),
            Path("missing".into()),
            signed("ping", ping),
        )
        .await;
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
        assert_eq!(failure_code(unknown).await, "webhook_source_not_found");
        store
            .set_webhook(
                "fixture",
                WebhookUpdate {
                    revision: 0,
                    source_generation: info.generation,
                    enabled: false,
                    branch: "main".into(),
                    secret: Some(secret.into()),
                },
                &crypto,
            )
            .await
            .unwrap();
        assert_eq!(
            receive(
                State(state.clone()),
                Path("fixture".into()),
                signed("ping", ping)
            )
            .await
            .status(),
            StatusCode::OK
        );
        let mut bad_signature = signed("ping", ping);
        bad_signature
            .headers_mut()
            .insert("x-hub-signature-256", "sha256=deadbeef".parse().unwrap());
        let unauthorized =
            receive(State(state.clone()), Path("fixture".into()), bad_signature).await;
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            failure_code(unauthorized).await,
            "webhook_signature_invalid"
        );
        let push = r#"{"repository":{"full_name":"Example/Skills"},"ref":"refs/heads/main","after":"0123456789012345678901234567890123456789"}"#;
        let disabled = receive(State(state), Path("fixture".into()), signed("push", push)).await;
        assert_eq!(disabled.status(), StatusCode::CONFLICT);
        assert_eq!(failure_code(disabled).await, "webhook_auto_update_disabled");
        let requested = store
            .set_webhook(
                "fixture",
                WebhookUpdate {
                    revision: 1,
                    source_generation: info.generation,
                    enabled: true,
                    branch: "main".into(),
                    secret: None,
                },
                &crypto,
            )
            .await
            .unwrap();
        assert!(requested.auto_update_enabled);
        assert!(!requested.enabled);
        assert!(!requested.ready);
        let pending = receive(
            State(WebhookState {
                store: store.clone(),
                crypto: crypto.clone(),
                notify: Arc::new(Notify::new()),
                telemetry: SyncTelemetry::default(),
            }),
            Path("fixture".into()),
            signed("push", push),
        )
        .await;
        assert_eq!(pending.status(), StatusCode::CONFLICT);
        assert_eq!(failure_code(pending).await, "webhook_source_not_ready");
        assert!(store.claim_webhook().await.unwrap().is_none());
        db.close().await;
    }

    #[test]
    fn signed_push_uses_configured_library_and_branch_only() {
        let config = WebhookPublic {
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
        };
        let base = serde_json::json!({
            "repository": {"full_name":"Example/Skills"},
            "ref": "refs/heads/main",
            "after": "0123456789012345678901234567890123456789",
            "deleted": false
        });
        let event: PushEvent = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(
            eligible(&event, &config).unwrap().1,
            "0123456789012345678901234567890123456789"
        );
        let mut wrong = base.clone();
        wrong["repository"]["full_name"] = "SomebodyElse/Skills".into();
        assert!(eligible(&serde_json::from_value(wrong).unwrap(), &config).is_none());
        let mut wrong = base.clone();
        wrong["ref"] = "refs/heads/another".into();
        assert!(eligible(&serde_json::from_value(wrong).unwrap(), &config).is_none());
        let mut wrong = base.clone();
        wrong["deleted"] = true.into();
        assert!(eligible(&serde_json::from_value(wrong).unwrap(), &config).is_none());
        let mut wrong = base;
        wrong["after"] = "0000000000000000000000000000000000000000".into();
        assert!(eligible(&serde_json::from_value(wrong).unwrap(), &config).is_none());
    }
}
