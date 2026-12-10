//! Public GitHub webhook admission for individually configured Skills Manager sources.
//! The operator configures repository, branch, workflow and secret through the
//! authenticated Panel proxy. All state, verification and execution belong to
//! the Hand; no Control Panel is consulted at runtime.
use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    routing::post,
};
use briareus_skills_registry::{
    SkillError, SkillStore, git_commit, sha256, slug,
    webhook_config::{WebhookCrypto, WebhookPublic},
};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;
use tokio::sync::Notify;

const MAX_BODY_BYTES: usize = 256 * 1024;

#[derive(Clone)]
struct WebhookState {
    store: SkillStore,
    crypto: WebhookCrypto,
    notify: Arc<Notify>,
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}
#[derive(Deserialize)]
struct Workflow {
    path: String,
}
#[derive(Deserialize)]
struct WorkflowRun {
    id: i64,
    status: String,
    conclusion: Option<String>,
    event: String,
    head_branch: String,
    head_sha: String,
    head_repository: Option<Repository>,
}
#[derive(Deserialize)]
struct WorkflowEvent {
    action: Option<String>,
    repository: Repository,
    workflow: Option<Workflow>,
    workflow_run: Option<WorkflowRun>,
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

fn eligible<'a>(event: &'a WorkflowEvent, config: &WebhookPublic) -> Option<(i64, &'a str)> {
    if event.action.as_deref() != Some("completed")
        || event.repository.full_name != config.repository
        || event.workflow.as_ref()?.path != config.workflow_path
    {
        return None;
    }
    let run = event.workflow_run.as_ref()?;
    if run.id <= 0
        || run.status != "completed"
        || run.conclusion.as_deref() != Some("success")
        || !matches!(run.event.as_str(), "push" | "workflow_dispatch")
        || run.head_branch != config.branch
        || run.head_repository.as_ref()?.full_name != config.repository
        || !git_commit(&run.head_sha)
    {
        return None;
    }
    Some((run.id, &run.head_sha))
}

async fn receive(
    State(state): State<WebhookState>,
    Path(source): Path<String>,
    request: Request<Body>,
) -> StatusCode {
    if !slug(&source) || request.uri().query().is_some() {
        return StatusCode::BAD_REQUEST;
    }
    let headers = request.headers();
    let Some(signature) = one_header(headers, "x-hub-signature-256") else {
        return StatusCode::UNAUTHORIZED;
    };
    let Some(event_name) = one_header(headers, "x-github-event") else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(delivery) = one_header(headers, "x-github-delivery") else {
        return StatusCode::BAD_REQUEST;
    };
    let delivery = delivery.to_owned();
    let event_name = event_name.to_owned();
    let signature = signature.to_owned();
    let Ok(body) = to_bytes(request.into_body(), MAX_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE;
    };
    let Ok(config) = state.store.webhook_info(&source, &state.crypto).await else {
        return StatusCode::NOT_FOUND;
    };
    if !config.enabled {
        return StatusCode::NOT_FOUND;
    }
    let Ok(Some(secret)) = state.store.webhook_secret(&source, &state.crypto).await else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    if !signature_valid(&secret, &body, &signature) {
        return StatusCode::UNAUTHORIZED;
    }
    if event_name == "ping" {
        let Ok(payload) = serde_json::from_slice::<WorkflowEvent>(&body) else {
            return StatusCode::BAD_REQUEST;
        };
        return if payload.repository.full_name == config.repository {
            StatusCode::OK
        } else {
            StatusCode::NO_CONTENT
        };
    }
    if event_name != "workflow_run" {
        return StatusCode::NO_CONTENT;
    }
    let Ok(event) = serde_json::from_slice::<WorkflowEvent>(&body) else {
        return StatusCode::BAD_REQUEST;
    };
    let Some((run_id, sha)) = eligible(&event, &config) else {
        return StatusCode::NO_CONTENT;
    };
    match state
        .store
        .enqueue_webhook(&delivery, &source, run_id, sha, config.revision)
        .await
    {
        Ok(_) => {
            state.notify.notify_one();
            StatusCode::ACCEPTED
        }
        Err(SkillError::Limit) => StatusCode::TOO_MANY_REQUESTS,
        Err(SkillError::Integrity | SkillError::InvalidSource) => StatusCode::CONFLICT,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn category(error: SkillError) -> &'static str {
    match error {
        SkillError::Limit => "revision_limit",
        SkillError::Disabled => "source_disabled",
        SkillError::InvalidSource | SkillError::Manifest | SkillError::Metadata => "invalid_source",
        SkillError::Conflict | SkillError::Policy => "policy_conflict",
        SkillError::Unavailable => "github_unavailable",
        _ => "registry_unavailable",
    }
}

async fn execute_job(
    store: &SkillStore,
    crypto: &WebhookCrypto,
    job: &briareus_skills_registry::webhook_queue::WebhookJob,
) {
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
            // Fixed, auditable non-human actor label, never an identity grant.
            let origin = sha256(b"briareus:skills-manager:verified-github-webhook");
            store
                .sync_github_verified(&job.source_id, info.generation, &job.head_sha, origin)
                .await
                .err()
                .map(category)
        }
        (Ok(_), Ok(_)) => Some("source_disabled"),
        _ => Some("registry_unavailable"),
    };
    if store.finish_webhook(job, error).await.is_err() {
        eprintln!("Skills Manager webhook: unable to finalize durable delivery");
    }
}

async fn worker(store: SkillStore, crypto: WebhookCrypto, notify: Arc<Notify>) {
    loop {
        match store.claim_webhook().await {
            Ok(Some(job)) => execute_job(&store, &crypto, &job).await,
            Ok(None) => {
                tokio::select! {
                    _ = notify.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(15)) => {},
                }
            }
            Err(_) => {
                eprintln!("Skills Manager webhook: inbox temporarily unavailable");
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }
    }
}

/// The owner database must be initialized before exposing the route.
/// A missing per-source configuration rejects the public call without a
/// fallback webhook secret or any Control Panel dependency.
pub fn router(store: SkillStore, service_token: &str) -> anyhow::Result<Router> {
    let crypto = WebhookCrypto::from_service_token(service_token)?;
    let notify = Arc::new(Notify::new());
    let state = WebhookState {
        store: store.clone(),
        crypto: crypto.clone(),
        notify: notify.clone(),
    };
    tokio::spawn(worker(store, crypto, notify));
    Ok(Router::new()
        .route("/webhooks/github/{source}", post(receive))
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
                    workflow_path: ".github/workflows/skills.yml".into(),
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
        };
        let request = Request::builder()
            .method("POST")
            .uri("/webhooks/github/fixture")
            .header("x-github-event", "workflow_run")
            .header("x-github-delivery", "843ca217-72b4-4a59-af39-11e508a63421")
            .header("x-hub-signature-256", "sha256=broken")
            .body(Body::from("{}"))
            .unwrap();
        assert_eq!(
            receive(State(state), Path("fixture".into()), request).await,
            StatusCode::NOT_FOUND
        );
        assert!(store.claim_webhook().await.unwrap().is_none());
        db.close().await;
    }

    #[test]
    fn configured_repository_and_workflow_select_event() {
        let config = WebhookPublic {
            source: "fixture".into(),
            repository: "Example/Skills".into(),
            revision: 1,
            configured: true,
            enabled: true,
            needs_rekey: false,
            branch: "main".into(),
            workflow_path: ".github/workflows/skills.yml".into(),
            updated_at: 1,
            last_delivery_status: None,
            last_delivery_error: None,
            last_delivery_at: None,
        };
        let base = serde_json::json!({
            "action":"completed", "repository":{"full_name":"Example/Skills"},
            "workflow":{"path":".github/workflows/skills.yml"},
            "workflow_run":{"id":123,"status":"completed","conclusion":"success",
                "event":"push","head_branch":"main",
                "head_sha":"0123456789012345678901234567890123456789",
                "head_repository":{"full_name":"Example/Skills"}}
        });
        let event: WorkflowEvent = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(eligible(&event, &config).unwrap().0, 123);
        let mut wrong = base.clone();
        wrong["repository"]["full_name"] = "SomebodyElse/Skills".into();
        assert!(eligible(&serde_json::from_value(wrong).unwrap(), &config).is_none());
        let mut wrong = base.clone();
        wrong["workflow"]["path"] = ".github/workflows/other.yml".into();
        assert!(eligible(&serde_json::from_value(wrong).unwrap(), &config).is_none());
        let mut wrong = base;
        wrong["workflow_run"]["conclusion"] = "failure".into();
        assert!(eligible(&serde_json::from_value(wrong).unwrap(), &config).is_none());
    }
}
