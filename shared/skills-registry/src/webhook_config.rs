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

#[derive(Default)]
struct DeliveryInfo {
    status: Option<String>,
    error: Option<String>,
    at: Option<i64>,
}

impl DeliveryInfo {
    fn attach(self, public: &mut WebhookPublic) {
        public.last_delivery_status = self.status;
        public.last_delivery_error = self.error;
        public.last_delivery_at = self.at;
    }
}

macro_rules! save_webhook {
    ($pool:expr, $sql:expr, $source:expr, $change:expr, $encrypted:expr, $updated_at:expr) => {
        sqlx::query($sql)
            .bind($source)
            .bind($change.enabled)
            .bind("")
            .bind(&$change.branch)
            .bind($encrypted)
            .bind($updated_at)
            .bind($change.revision)
            .execute($pool)
            .await
            .map_err(|_| SkillError::Storage)?
            .rows_affected()
    };
}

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
    info.source.kind == SourceKind::Github && info.settings.enabled && info.active.is_some()
}

fn valid_secret(value: &str) -> bool {
    (32..=256).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_graphic())
}

fn webhook_public(
    source: &str,
    info: SourceInfo,
    row: Option<StoredConfig>,
    delivery: DeliveryInfo,
    crypto: &WebhookCrypto,
) -> Result<WebhookPublic> {
    match row {
        Some(row) => configured_webhook(source, info, row, delivery, crypto),
        None => Ok(unconfigured_webhook(source, info, delivery)),
    }
}

fn configured_webhook(
    source: &str,
    info: SourceInfo,
    row: StoredConfig,
    delivery: DeliveryInfo,
    crypto: &WebhookCrypto,
) -> Result<WebhookPublic> {
    let (revision, enabled, _, branch, encrypted, updated_at) = row;
    if !valid_branch(&branch) {
        return Err(SkillError::Integrity);
    }
    let usable = crypto
        .decrypt(&encrypted)
        .is_ok_and(|secret| valid_secret(&secret));
    let mut public = unconfigured_webhook(source, info, delivery);
    public.revision = revision;
    public.configured = usable;
    public.auto_update_enabled = enabled;
    public.enabled = enabled && usable && public.ready;
    public.needs_rekey = !usable;
    public.branch = branch;
    public.updated_at = updated_at;
    Ok(public)
}

fn unconfigured_webhook(source: &str, info: SourceInfo, delivery: DeliveryInfo) -> WebhookPublic {
    let ready = source_ready(&info);
    let mut public = WebhookPublic {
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
        last_delivery_status: None,
        last_delivery_error: None,
        last_delivery_at: None,
    };
    delivery.attach(&mut public);
    public
}

fn validate_webhook_update(source: &str, change: &WebhookUpdate) -> Result<()> {
    if !slug(source) || change.revision < 0 || !valid_branch(&change.branch) {
        return Err(SkillError::InvalidSource);
    }
    Ok(())
}

fn validate_webhook_source(info: &SourceInfo, change: &WebhookUpdate) -> Result<()> {
    if info.generation != change.source_generation {
        return Err(SkillError::Conflict);
    }
    if info.source.kind != SourceKind::Github {
        return Err(SkillError::InvalidSource);
    }
    Ok(())
}

fn seal_webhook_secret(
    old: Option<&StoredConfig>,
    secret: Option<&str>,
    crypto: &WebhookCrypto,
) -> Result<String> {
    match (old, secret) {
        (_, Some(secret)) if valid_secret(secret) => Ok(crypto.encrypt(secret)),
        (Some((_, _, _, _, previous, _)), None) => {
            let saved = crypto.decrypt(previous)?;
            Ok(crypto.encrypt(&saved))
        }
        _ => Err(SkillError::InvalidSource),
    }
}

fn validate_webhook_revision(old: Option<&StoredConfig>, revision: i64) -> Result<()> {
    if old.map_or(revision != 0, |row| row.0 != revision) {
        return Err(SkillError::Conflict);
    }
    Ok(())
}

async fn persist_webhook(
    db: &Database,
    source: &str,
    change: &WebhookUpdate,
    encrypted: &str,
    updated_at: i64,
) -> Result<()> {
    let sql = "INSERT INTO skill_webhook_configs (source_id,revision,enabled,workflow_path,branch,encrypted_secret,updated_at) VALUES ($1,1,$2,$3,$4,$5,$6) ON CONFLICT(source_id) DO UPDATE SET revision=skill_webhook_configs.revision+1,enabled=excluded.enabled,workflow_path=excluded.workflow_path,branch=excluded.branch,encrypted_secret=excluded.encrypted_secret,updated_at=excluded.updated_at WHERE skill_webhook_configs.revision=$7";
    let affected = match db {
        Database::Postgres(pool) => save_webhook!(pool, sql, source, change, encrypted, updated_at),
        Database::Sqlite(pool) => save_webhook!(pool, sql, source, change, encrypted, updated_at),
    };
    if affected != 1 {
        return Err(SkillError::Conflict);
    }
    Ok(())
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

    async fn delivery_info(&self, source: &str) -> Result<DeliveryInfo> {
        let Some((status, error, at)) = self.last_webhook_delivery(source).await? else {
            return Ok(DeliveryInfo::default());
        };
        Ok(DeliveryInfo {
            status: Some(status),
            error: (!error.is_empty()).then_some(error),
            at: Some(at),
        })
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
        let delivery = self.delivery_info(source).await?;
        webhook_public(source, info, row, delivery, crypto)
    }

    /// Hand-owned write. The operator supplies one write-only secret through the
    /// authenticated Panel proxy; no Panel callback or runtime Panel dependency.
    pub async fn set_webhook(
        &self,
        source: &str,
        change: WebhookUpdate,
        crypto: &WebhookCrypto,
    ) -> Result<WebhookPublic> {
        validate_webhook_update(source, &change)?;
        let _lock = self.writes.lock().await;
        let info = self.info(source).await?;
        validate_webhook_source(&info, &change)?;
        let old = self.stored_webhook(source).await?;
        let encrypted = seal_webhook_secret(old.as_ref(), change.secret.as_deref(), crypto)?;
        validate_webhook_revision(old.as_ref(), change.revision)?;
        persist_webhook(&self.db, source, &change, &encrypted, time_now()).await?;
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
        SourceSpec,
        database::{Database, DatabaseSettings},
    };
    use tokio::task::JoinHandle;

    const TOKEN: &str = "synthetic-node-service-token-for-tests";
    const SECRET: &str = "example-synthetic-webhook-secret-123456789";

    struct WebhookFixture {
        db: Database,
        store: SkillStore,
        generation: u64,
    }

    impl WebhookFixture {
        async fn start() -> Self {
            let db = test_database().await;
            let store = SkillStore::new(db.clone());
            let info = store.create(source_spec()).await.unwrap();
            Self {
                db,
                store,
                generation: info.generation,
            }
        }

        fn update(&self, revision: i64, enabled: bool, secret: Option<&str>) -> WebhookUpdate {
            WebhookUpdate {
                revision,
                source_generation: self.generation,
                enabled,
                branch: "main".into(),
                secret: secret.map(str::to_owned),
            }
        }

        async fn save(
            &self,
            crypto: &WebhookCrypto,
            revision: i64,
            enabled: bool,
            secret: Option<&str>,
        ) -> WebhookPublic {
            self.store
                .set_webhook("fixture", self.update(revision, enabled, secret), crypto)
                .await
                .unwrap()
        }

        async fn stored(&self) -> StoredConfig {
            self.store.stored_webhook("fixture").await.unwrap().unwrap()
        }

        async fn info(&self, crypto: &WebhookCrypto) -> WebhookPublic {
            self.store.webhook_info("fixture", crypto).await.unwrap()
        }

        async fn secret(&self, crypto: &WebhookCrypto) -> Option<Zeroizing<String>> {
            self.store.webhook_secret("fixture", crypto).await.unwrap()
        }

        async fn close(self) {
            self.db.close().await;
        }
    }

    fn source_spec() -> SourceSpec {
        SourceSpec {
            id: "fixture".into(),
            kind: SourceKind::Github,
            repository: "Example/Skills".into(),
            marketplace_root: String::new(),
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

    async fn start_private_server(fixture: &WebhookFixture) -> (String, JoinHandle<()>) {
        let router = crate::routes::router(fixture.store.clone(), TOKEN).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (address, server)
    }

    fn private_update_request(
        client: &reqwest::Client,
        address: &str,
        generation: u64,
        secret: &str,
    ) -> reqwest::RequestBuilder {
        client
            .put(format!(
                "http://{address}/private/skills/sources/fixture/webhook"
            ))
            .bearer_auth(TOKEN)
            .header(
                briareus_skills_contracts::SKILLS_OPERATOR_HEADER,
                "a".repeat(64),
            )
            .json(&serde_json::json!({
                "revision": 0, "source_generation": generation,
                "enabled": false, "branch": "main", "secret": secret
            }))
    }

    async fn send_update_request(address: &str, generation: u64, secret: &str) -> u16 {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        private_update_request(&client, address, generation, secret)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    async fn send_private_update(fixture: &WebhookFixture, secret: &str) -> (u16, JoinHandle<()>) {
        let (address, server) = start_private_server(fixture).await;
        (
            send_update_request(&address, fixture.generation, secret).await,
            server,
        )
    }

    fn source_info() -> SourceInfo {
        SourceInfo {
            source: source_spec(),
            generation: 1,
            active: None,
            commit: None,
            settings: crate::Settings::default(),
        }
    }

    fn assert_initial_state(initial: &WebhookPublic) {
        assert!(initial.auto_update_enabled);
        assert!(!initial.enabled);
        assert!(!initial.ready);
    }

    fn assert_saved_state(status: &WebhookPublic) {
        assert_eq!(status.repository, "Example/Skills");
        assert!(!status.enabled);
        assert!(!status.auto_update_enabled);
        assert!(!status.ready);
        assert!(status.configured);
    }

    fn assert_secret_not_serialized(status: &WebhookPublic, row: &StoredConfig) {
        let public = serde_json::to_string(status).unwrap();
        assert!(!public.contains("synthetic-webhook-secret"));
        assert!(!row.4.contains("synthetic-webhook-secret"));
    }

    fn assert_legacy_ciphertext(
        old_crypto: &WebhookCrypto,
        new_crypto: &WebhookCrypto,
        row: &StoredConfig,
    ) {
        assert!(old_crypto.current.decrypt(&row.4).is_ok());
        assert!(new_crypto.current.decrypt(&row.4).is_err());
        assert!(new_crypto.legacy_bearer.decrypt(&row.4).is_ok());
    }

    fn assert_resealed_ciphertext(
        old_crypto: &WebhookCrypto,
        new_crypto: &WebhookCrypto,
        row: &StoredConfig,
    ) {
        assert!(new_crypto.current.decrypt(&row.4).is_ok());
        assert!(old_crypto.current.decrypt(&row.4).is_err());
    }

    async fn assert_private_api_ciphertext(fixture: &WebhookFixture, crypto: &WebhookCrypto) {
        let row = fixture.stored().await;
        assert!(crypto.current.decrypt(&row.4).is_ok());
        assert!(
            fixture
                .store
                .webhook_info("fixture", crypto)
                .await
                .unwrap()
                .configured
        );
    }

    async fn assert_legacy_is_readable(fixture: &WebhookFixture, crypto: &WebhookCrypto) {
        assert!(
            fixture
                .store
                .webhook_info("fixture", crypto)
                .await
                .unwrap()
                .configured
        );
    }

    async fn assert_secret_roundtrip(fixture: &WebhookFixture, crypto: &WebhookCrypto) {
        let secret = fixture.secret(crypto).await;
        assert_eq!(secret.as_deref().map(String::as_str), Some(SECRET));
    }

    async fn assert_rotation_needs_rekey(fixture: &WebhookFixture) {
        let different =
            WebhookCrypto::from_service_token("different-service-token-12345678901234567890")
                .unwrap();
        let rotated = fixture.info(&different).await;
        assert!(rotated.needs_rekey);
        assert!(!rotated.enabled);
        assert!(!rotated.configured);
    }

    async fn assert_legacy_reseal(fixture: &WebhookFixture) {
        let old_crypto = WebhookCrypto::from_service_token(&format!("Bearer {TOKEN}")).unwrap();
        let new_crypto = WebhookCrypto::from_service_token(TOKEN).unwrap();
        let old = fixture
            .save(
                &old_crypto,
                0,
                false,
                Some("synthetic-signing-secret-for-migration-12345"),
            )
            .await;
        let before = fixture.stored().await;
        assert_legacy_ciphertext(&old_crypto, &new_crypto, &before);
        assert_legacy_is_readable(fixture, &new_crypto).await;
        let updated = fixture.save(&new_crypto, old.revision, true, None).await;
        assert!(updated.configured);
        assert_resealed_ciphertext(&old_crypto, &new_crypto, &fixture.stored().await);
    }

    #[tokio::test]
    async fn private_api_and_public_reader_use_the_same_raw_token_key() {
        let fixture = WebhookFixture::start().await;
        let (status, server) =
            send_private_update(&fixture, "synthetic-signing-secret-for-routing-test-12345").await;
        assert_eq!(status, 200);
        let crypto = WebhookCrypto::from_service_token(TOKEN).unwrap();
        assert_private_api_ciphertext(&fixture, &crypto).await;
        server.abort();
        fixture.close().await;
    }

    #[tokio::test]
    async fn legacy_bearer_ciphertext_remains_usable_and_reseals_on_save() {
        let fixture = WebhookFixture::start().await;
        assert_legacy_reseal(&fixture).await;
        fixture.close().await;
    }

    #[test]
    fn source_readiness_requires_enabled_current_content() {
        let mut info = source_info();
        assert!(!source_ready(&info));
        info.active = Some("a".repeat(64));
        info.commit = Some("b".repeat(40));
        info.settings.enabled = true;
        assert!(source_ready(&info));
        info.settings.enabled = false;
        assert!(!source_ready(&info));
    }

    #[tokio::test]
    async fn cipher_and_metadata_hide_and_persist_secret() {
        let fixture = WebhookFixture::start().await;
        let crypto =
            WebhookCrypto::from_service_token("synthetic-service-token-12345678901234567890")
                .unwrap();
        assert_initial_state(&fixture.info(&crypto).await);
        let status = fixture.save(&crypto, 0, false, Some(SECRET)).await;
        assert_saved_state(&status);
        let row = fixture.stored().await;
        assert_secret_not_serialized(&status, &row);
        assert_secret_roundtrip(&fixture, &crypto).await;
        assert_rotation_needs_rekey(&fixture).await;
        fixture.close().await;
    }
}
