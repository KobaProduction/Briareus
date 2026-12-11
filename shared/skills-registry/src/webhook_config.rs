//! Hand-owned, encrypted per-source GitHub webhook configuration.
//! The existing node service credential wraps secrets at rest; no webhook
//! credential is ever provisioned through Compose or an environment variable.
//! Rotating the service credential requires re-sealing webhook secrets first.
//! A bounded read-only compatibility key handles the former HTTP Bearer-prefixed
//! writer; new secrets and settings-only re-seals use the raw-token key.
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use fernet::Fernet;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::{Result, SkillError, SkillStore, SourceInfo, SourceKind, database::Database, slug};

#[derive(Clone)]
pub struct WebhookCrypto {
    current: Fernet,
    // Transitional reader for secrets saved with the HTTP Bearer prefix.
    legacy_bearer: Fernet,
}

impl WebhookCrypto {
    fn derive(token: &str) -> Result<Fernet> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(token.as_bytes()).map_err(|_| SkillError::Integrity)?;
        mac.update(b"briareus:v1:skills-manager:webhook-secret:v1");
        let key = Zeroizing::new(URL_SAFE.encode(mac.finalize().into_bytes()));
        Fernet::new(&key).ok_or(SkillError::Integrity)
    }

    pub fn from_service_token(token: &str) -> Result<Self> {
        if token.is_empty() {
            return Err(SkillError::Integrity);
        }
        let legacy = Zeroizing::new(format!("Bearer {token}"));
        Ok(Self {
            current: Self::derive(token)?,
            legacy_bearer: Self::derive(&legacy)?,
        })
    }

    fn encrypt(&self, secret: &str) -> String {
        self.current.encrypt(secret.as_bytes())
    }

    fn decrypt(&self, ciphertext: &str) -> Result<Zeroizing<String>> {
        let bytes = Zeroizing::new(
            self.current
                .decrypt(ciphertext)
                .or_else(|_| self.legacy_bearer.decrypt(ciphertext))
                .map_err(|_| SkillError::Integrity)?,
        );
        let text = std::str::from_utf8(&bytes).map_err(|_| SkillError::Integrity)?;
        Ok(Zeroizing::new(text.to_owned()))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct WebhookPublic {
    pub source: String,
    pub repository: String,
    pub revision: i64,
    pub configured: bool,
    /// Operator preference, default-on for a newly configured source.
    pub auto_update_enabled: bool,
    /// Effective runtime state: requested, decryptable, and source eligible.
    pub enabled: bool,
    pub ready: bool,
    pub needs_rekey: bool,
    pub branch: String,
    pub updated_at: i64,
    pub last_delivery_status: Option<String>,
    pub last_delivery_error: Option<String>,
    pub last_delivery_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookUpdate {
    pub revision: i64,
    pub source_generation: u64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    pub branch: String,
    pub secret: Option<String>,
}

type StoredConfig = (i64, bool, String, String, String, i64);

fn time_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX))
}

pub(crate) fn valid_branch(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('/')
        && !value.starts_with('.')
        && !value.ends_with(['/', '.'])
        && !value.contains("..")
        && !value.contains("//")
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'/' | b'-' | b'_' | b'.'))
}

fn default_enabled() -> bool {
    true
}

fn source_ready(info: &SourceInfo) -> bool {
    info.source.kind == SourceKind::Github
        && info.settings.enabled
        && info.revisions.iter().any(|revision| {
            Some(&revision.digest) == info.active.as_ref()
                && revision.approved
                && revision.parent_revision.is_none()
        })
}

fn valid_secret(value: &str) -> bool {
    (32..=256).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_graphic())
}

impl SkillStore {
    pub(crate) async fn configured_branch(&self, source: &str) -> Result<Option<String>> {
        match self.stored_webhook(source).await? {
            Some((_, _, _, branch, _, _)) if valid_branch(&branch) => Ok(Some(branch)),
            Some(_) => Err(SkillError::Integrity),
            None => Ok(None),
        }
    }

    async fn stored_webhook(&self, source: &str) -> Result<Option<StoredConfig>> {
        let sql = "SELECT revision,enabled,workflow_path,branch,encrypted_secret,updated_at FROM skill_webhook_configs WHERE source_id=$1";
        let result = match &self.db {
            Database::Postgres(pool) => sqlx::query_as(sql).bind(source).fetch_optional(pool).await,
            Database::Sqlite(pool) => sqlx::query_as(sql).bind(source).fetch_optional(pool).await,
        };
        result.map_err(|_| SkillError::Storage)
    }

    async fn last_webhook_delivery(&self, source: &str) -> Result<Option<(String, String, i64)>> {
        let sql = "SELECT status,last_error,received_at FROM skill_webhook_deliveries WHERE source_id=$1 ORDER BY received_at DESC LIMIT 1";
        let result = match &self.db {
            Database::Postgres(pool) => sqlx::query_as(sql).bind(source).fetch_optional(pool).await,
            Database::Sqlite(pool) => sqlx::query_as(sql).bind(source).fetch_optional(pool).await,
        };
        result.map_err(|_| SkillError::Storage)
    }

    pub async fn webhook_info(
        &self,
        source: &str,
        crypto: &WebhookCrypto,
    ) -> Result<WebhookPublic> {
        if !slug(source) {
            return Err(SkillError::InvalidSource);
        }
        let info = self.info(source).await?;
        if info.source.kind != SourceKind::Github {
            return Err(SkillError::InvalidSource);
        }
        let ready = source_ready(&info);
        let row = self.stored_webhook(source).await?;
        let (last_delivery_status, last_delivery_error, last_delivery_at) =
            match self.last_webhook_delivery(source).await? {
                Some((status, error, at)) => (
                    Some(status),
                    if error.is_empty() { None } else { Some(error) },
                    Some(at),
                ),
                None => (None, None, None),
            };
        if let Some((revision, enabled, _workflow_path, branch, encrypted, updated_at)) = row {
            let usable = crypto
                .decrypt(&encrypted)
                .is_ok_and(|secret| valid_secret(&secret));
            if !valid_branch(&branch) {
                return Err(SkillError::Integrity);
            }
            return Ok(WebhookPublic {
                source: source.into(),
                repository: info.source.repository,
                revision,
                configured: usable,
                auto_update_enabled: enabled,
                enabled: enabled && usable && ready,
                ready,
                needs_rekey: !usable,
                branch,
                updated_at,
                last_delivery_status,
                last_delivery_error,
                last_delivery_at,
            });
        }
        Ok(WebhookPublic {
            source: source.into(),
            repository: info.source.repository,
            revision: 0,
            configured: false,
            auto_update_enabled: true,
            enabled: false,
            ready,
            needs_rekey: false,
            branch: String::new(),
            updated_at: 0,
            last_delivery_status,
            last_delivery_error,
            last_delivery_at,
        })
    }

    /// Hand-owned write. The operator supplies one write-only secret through the
    /// authenticated Panel proxy; no Panel callback or runtime Panel dependency.
    pub async fn set_webhook(
        &self,
        source: &str,
        change: WebhookUpdate,
        crypto: &WebhookCrypto,
    ) -> Result<WebhookPublic> {
        if !slug(source) || change.revision < 0 || !valid_branch(&change.branch) {
            return Err(SkillError::InvalidSource);
        }
        let _lock = self.writes.lock().await;
        let info = self.info(source).await?;
        if info.generation != change.source_generation {
            return Err(SkillError::Conflict);
        }
        if info.source.kind != SourceKind::Github {
            return Err(SkillError::InvalidSource);
        }
        let old = self.stored_webhook(source).await?;
        let encrypted = match (old.as_ref(), change.secret) {
            (_, Some(secret)) if valid_secret(&secret) => crypto.encrypt(&secret),
            (Some((_, _, _, _, previous, _)), None) => {
                // A settings-only save also re-seals pre-fix ciphertext under
                // the canonical raw service-token key without exposing it.
                let saved = crypto.decrypt(previous)?;
                crypto.encrypt(&saved)
            }
            _ => return Err(SkillError::InvalidSource),
        };
        if old
            .as_ref()
            .map_or(change.revision != 0, |row| row.0 != change.revision)
        {
            return Err(SkillError::Conflict);
        }
        let updated_at = time_now();
        let sql = "INSERT INTO skill_webhook_configs (source_id,revision,enabled,workflow_path,branch,encrypted_secret,updated_at) VALUES ($1,1,$2,$3,$4,$5,$6) ON CONFLICT(source_id) DO UPDATE SET revision=skill_webhook_configs.revision+1,enabled=excluded.enabled,workflow_path=excluded.workflow_path,branch=excluded.branch,encrypted_secret=excluded.encrypted_secret,updated_at=excluded.updated_at WHERE skill_webhook_configs.revision=$7";
        macro_rules! save {
            ($pool:expr) => {
                sqlx::query(sql)
                    .bind(source)
                    .bind(change.enabled)
                    .bind("")
                    .bind(&change.branch)
                    .bind(&encrypted)
                    .bind(updated_at)
                    .bind(change.revision)
                    .execute($pool)
                    .await
                    .map_err(|_| SkillError::Storage)?
                    .rows_affected()
            };
        }
        let affected = match &self.db {
            Database::Postgres(pool) => save!(pool),
            Database::Sqlite(pool) => save!(pool),
        };
        if affected != 1 {
            return Err(SkillError::Conflict);
        }
        self.webhook_info(source, crypto).await
    }

    pub async fn webhook_secret(
        &self,
        source: &str,
        crypto: &WebhookCrypto,
    ) -> Result<Option<Zeroizing<String>>> {
        let info = self.webhook_info(source, crypto).await?;
        // A configured secret also authenticates GitHub's initial ping while
        // source updates are disabled. The listener still gates pushes.
        if !info.configured {
            return Ok(None);
        }
        let Some((_, _, _, _, encrypted, _)) = self.stored_webhook(source).await? else {
            return Err(SkillError::Integrity);
        };
        Ok(Some(crypto.decrypt(&encrypted)?))
    }
}

#[derive(Clone)]
struct WebhookAdminState {
    store: SkillStore,
    crypto: WebhookCrypto,
}

fn authenticated_operator(headers: &axum::http::HeaderMap) -> Result<()> {
    let mut values = headers
        .get_all(briareus_skills_contracts::SKILLS_OPERATOR_HEADER)
        .iter();
    let principal = values
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or(SkillError::Denied)?;
    if values.next().is_some() || !briareus_skills_contracts::valid_principal_key(principal) {
        return Err(SkillError::Denied);
    }
    Ok(())
}

async fn get_webhook(
    axum::extract::State(state): axum::extract::State<WebhookAdminState>,
    axum::extract::Path(source): axum::extract::Path<String>,
) -> std::result::Result<axum::Json<WebhookPublic>, crate::routes::ApiError> {
    Ok(axum::Json(
        state.store.webhook_info(&source, &state.crypto).await?,
    ))
}

async fn put_webhook(
    axum::extract::State(state): axum::extract::State<WebhookAdminState>,
    axum::extract::Path(source): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    axum::Json(change): axum::Json<WebhookUpdate>,
) -> std::result::Result<axum::Json<WebhookPublic>, crate::routes::ApiError> {
    authenticated_operator(&headers)?;
    Ok(axum::Json(
        state
            .store
            .set_webhook(&source, change, &state.crypto)
            .await?,
    ))
}

pub(crate) fn admin_routes(
    store: SkillStore,
    token: &str,
) -> anyhow::Result<axum::Router<SkillStore>> {
    use axum::routing::get;
    let crypto = WebhookCrypto::from_service_token(token)?;
    Ok(axum::Router::new()
        .route(
            "/private/skills/sources/{source}/webhook",
            get(get_webhook).put(put_webhook),
        )
        .with_state(WebhookAdminState { store, crypto }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        RevisionInfo, SourceSpec,
        database::{Database, DatabaseSettings},
    };

    #[tokio::test]
    async fn private_api_and_public_reader_use_the_same_raw_token_key() {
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
        let token = "synthetic-node-service-token-for-tests";
        let router = crate::routes::router(store.clone(), token).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let result = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .put(format!(
                "http://{address}/private/skills/sources/fixture/webhook"
            ))
            .bearer_auth(token)
            .header(
                briareus_skills_contracts::SKILLS_OPERATOR_HEADER,
                "a".repeat(64),
            )
            .json(&serde_json::json!({
                "revision": 0,
                "source_generation": info.generation,
                "enabled": false,
                "branch": "main",
                "secret": "synthetic-signing-secret-for-routing-test-12345"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status().as_u16(), 200);
        let crypto = WebhookCrypto::from_service_token(token).unwrap();
        let row = store.stored_webhook("fixture").await.unwrap().unwrap();
        assert!(crypto.current.decrypt(&row.4).is_ok());
        assert!(
            store
                .webhook_info("fixture", &crypto)
                .await
                .unwrap()
                .configured
        );
        server.abort();
        db.close().await;
    }

    #[tokio::test]
    async fn legacy_bearer_ciphertext_remains_usable_and_reseals_on_save() {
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
        let token = "synthetic-node-service-token-for-tests";
        let old_crypto = WebhookCrypto::from_service_token(&format!("Bearer {token}")).unwrap();
        let new_crypto = WebhookCrypto::from_service_token(token).unwrap();
        let old = store
            .set_webhook(
                "fixture",
                WebhookUpdate {
                    revision: 0,
                    source_generation: info.generation,
                    enabled: false,
                    branch: "main".into(),
                    secret: Some("synthetic-signing-secret-for-migration-12345".into()),
                },
                &old_crypto,
            )
            .await
            .unwrap();
        let before = store.stored_webhook("fixture").await.unwrap().unwrap();
        assert!(new_crypto.current.decrypt(&before.4).is_err());
        assert!(new_crypto.legacy_bearer.decrypt(&before.4).is_ok());
        assert!(
            store
                .webhook_info("fixture", &new_crypto)
                .await
                .unwrap()
                .configured
        );
        let updated = store
            .set_webhook(
                "fixture",
                WebhookUpdate {
                    revision: old.revision,
                    source_generation: info.generation,
                    enabled: true,
                    branch: "main".into(),
                    secret: None,
                },
                &new_crypto,
            )
            .await
            .unwrap();
        assert!(updated.configured);
        let after = store.stored_webhook("fixture").await.unwrap().unwrap();
        assert!(new_crypto.current.decrypt(&after.4).is_ok());
        assert!(old_crypto.current.decrypt(&after.4).is_err());
        db.close().await;
    }

    #[test]
    fn readiness_requires_enabled_approved_unedited_active_revision() {
        let mut info = SourceInfo {
            source: SourceSpec {
                id: "fixture".into(),
                kind: SourceKind::Github,
                repository: "Example/Skills".into(),
                marketplace_root: String::new(),
            },
            generation: 1,
            active: None,
            settings: crate::Settings::default(),
            revisions: Vec::new(),
        };
        assert!(!source_ready(&info));
        info.active = Some("approved".into());
        info.revisions.push(RevisionInfo {
            digest: "approved".into(),
            commit: Some("a".repeat(40)),
            parent_revision: None,
            approved: true,
            packages: 1,
            skills: 1,
        });
        info.settings.enabled = true;
        assert!(source_ready(&info));
        info.settings.enabled = false;
        assert!(!source_ready(&info));
        info.settings.enabled = true;
        info.revisions[0].approved = false;
        assert!(!source_ready(&info));
        info.revisions[0].approved = true;
        info.revisions[0].parent_revision = Some("original".into());
        assert!(!source_ready(&info));
    }

    #[tokio::test]
    async fn cipher_and_metadata_hide_and_persist_secret() {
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
        let initial = store.webhook_info("fixture", &crypto).await.unwrap();
        assert!(initial.auto_update_enabled);
        assert!(!initial.enabled);
        assert!(!initial.ready);
        let status = store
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
        assert_eq!(status.repository, "Example/Skills");
        assert!(!status.enabled);
        assert!(!status.auto_update_enabled);
        assert!(!status.ready);
        assert!(status.configured);
        let public = serde_json::to_string(&status).unwrap();
        assert!(!public.contains("synthetic-webhook-secret"));
        let row = store.stored_webhook("fixture").await.unwrap().unwrap();
        assert!(!row.4.contains("synthetic-webhook-secret"));
        assert_eq!(
            store
                .webhook_secret("fixture", &crypto)
                .await
                .unwrap()
                .as_deref()
                .map(String::as_str),
            Some("example-synthetic-webhook-secret-123456789")
        );
        let different =
            WebhookCrypto::from_service_token("different-service-token-12345678901234567890")
                .unwrap();
        let rotated = store.webhook_info("fixture", &different).await.unwrap();
        assert!(rotated.needs_rekey);
        assert!(!rotated.enabled);
        assert!(!rotated.configured);
        db.close().await;
    }
}
