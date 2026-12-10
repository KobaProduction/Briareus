//! Hand-owned, encrypted per-source GitHub webhook configuration.
//! The existing node service credential wraps secrets at rest; no webhook
//! credential is ever provisioned through Compose or an environment variable.
//! Rotating the service credential requires re-sealing webhook secrets first.
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use fernet::Fernet;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::{Result, SkillError, SkillStore, SourceKind, database::Database, slug};

#[derive(Clone)]
pub struct WebhookCrypto(Fernet);

impl WebhookCrypto {
    pub fn from_service_token(token: &str) -> Result<Self> {
        if token.is_empty() {
            return Err(SkillError::Integrity);
        }
        let mut mac =
            Hmac::<Sha256>::new_from_slice(token.as_bytes()).map_err(|_| SkillError::Integrity)?;
        mac.update(b"briareus:v1:skills-manager:webhook-secret:v1");
        let key = Zeroizing::new(URL_SAFE.encode(mac.finalize().into_bytes()));
        Fernet::new(&key).map(Self).ok_or(SkillError::Integrity)
    }

    fn encrypt(&self, secret: &str) -> String {
        self.0.encrypt(secret.as_bytes())
    }

    fn decrypt(&self, ciphertext: &str) -> Result<Zeroizing<String>> {
        let bytes = Zeroizing::new(
            self.0
                .decrypt(ciphertext)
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
    pub enabled: bool,
    pub needs_rekey: bool,
    pub branch: String,
    pub url: Option<String>,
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

/// Coolify generates an unsuffixed service URL for the _8001 Compose route.
/// Resolve from system-owned routing only, never from Control Panel or Host.
fn public_url(source: &str) -> Option<String> {
    let generated = std::env::var("SERVICE_URL_SKILLS_MANAGER_MCP_HAND").ok();
    let explicit = std::env::var("SERVICE_URL_SKILLS_MANAGER_MCP_HAND_8001").ok();
    configured_public_url(source, generated.as_deref(), explicit.as_deref())
}

fn configured_public_url(
    source: &str,
    generated: Option<&str>,
    explicit: Option<&str>,
) -> Option<String> {
    generated
        .and_then(|origin| verified_url(source, origin))
        .or_else(|| explicit.and_then(|origin| verified_url(source, origin)))
}

fn verified_url(source: &str, candidate: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(candidate).ok()?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.set_path(&format!("/webhooks/github/{source}"));
    Some(url.into())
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
                enabled: enabled && usable,
                needs_rekey: !usable,
                branch,
                url: public_url(source),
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
            enabled: false,
            needs_rekey: false,
            branch: String::new(),
            url: public_url(source),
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
        if change.enabled {
            let Some(active) = info
                .revisions
                .iter()
                .find(|r| Some(&r.digest) == info.active.as_ref())
            else {
                return Err(SkillError::Disabled);
            };
            if !info.settings.enabled || !active.approved || active.parent_revision.is_some() {
                return Err(SkillError::Conflict);
            }
        }
        let old = self.stored_webhook(source).await?;
        let encrypted = match (old.as_ref(), change.secret) {
            (_, Some(secret)) if valid_secret(&secret) => crypto.encrypt(&secret),
            (Some((_, _, _, _, previous, _)), None) => {
                crypto.decrypt(previous)?;
                previous.clone()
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
        if !info.enabled {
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
        SourceSpec,
        database::{Database, DatabaseSettings},
    };

    #[test]
    fn webhook_url_uses_coolify_runtime_name_and_never_uses_an_untrusted_host() {
        let expected = "https://skills.example.org/webhooks/github/library";
        assert_eq!(
            configured_public_url("library", Some("https://skills.example.org/"), Some("/")),
            Some(expected.into())
        );
        assert_eq!(
            configured_public_url("library", Some("http://insecure.example/"), None),
            None
        );
        assert_eq!(
            configured_public_url("library", None, Some("https://skills.example.org/")),
            Some(expected.into())
        );
    }

    #[test]
    fn webhook_url_is_absolute_and_uses_only_the_configured_https_origin() {
        assert_eq!(
            verified_url("library", "https://skills.example.org/").as_deref(),
            Some("https://skills.example.org/webhooks/github/library")
        );
        assert!(verified_url("library", "/webhooks/github/library").is_none());
        assert!(verified_url("library", "http://skills.example.org/").is_none());
        assert!(verified_url("library", "https://skills.example.org/private/").is_none());
        assert!(verified_url("library", "https://secret@skills.example.org/").is_none());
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
                .map(|_| true),
            None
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
