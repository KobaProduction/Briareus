//! Playwright-owned browser session configuration. The panel is only an editor.
//! Every external action reads current grants from this store, never from a panel cache.
use crate::external::ExternalPolicy;
use serde::{Deserialize, Serialize};
use sqlx::{
    PgPool, SqlitePool,
    postgres::{PgConnectOptions, PgPoolOptions},
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::{env, sync::Arc, time::Duration};
use thiserror::Error;
use tokio::sync::Mutex;
use uuid::Uuid;

pub const GUIDANCE: &str = "Use Briareus Internal Chromium by default. Only select External when the user explicitly requests or mentions an external browser. First list browser_sessions and reuse an existing session_id when suitable. New External sessions are created by agents, not by the user in Control Panel. Global browser-session creation policy may allow creation automatically or for a five-minute operator window. If disabled, ask for MCP user consent when the client supports elicitation; never treat an unsupported consent request as approval. Once admitted, connect using session_id; per-session rights and tab overrides are independent of global creation admission. Never use an unnamed legacy External connector. Refresh page snapshots after changing tabs.";

// Only the previous shipped built-in instruction is upgraded. Custom operator
// prompts are never overwritten by a deploy or ordinary settings read.
const PREVIOUS_BUILTIN_GUIDANCE: &str = "Use Briareus Internal Chromium by default. Use External only when the user explicitly asks for, mentions, or refers to an external browser session. Then list browser_sessions, choose the intended session_id and pass it on every browser call. You may create a new named session when the user requested External and no suitable session exists. Automatic connection attempts require no additional Briareus operator approval when enabled for that session. Never access unrelated Chrome groups or use a legacy mode=external without session_id. Refresh snapshots after changing tabs.";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rights {
    pub read: bool,
    pub navigate: bool,
    pub interact: bool,
    pub developer: bool,
    pub files: bool,
    pub unsafe_code: bool,
}
impl Default for Rights {
    fn default() -> Self {
        Self {
            read: true,
            navigate: true,
            interact: true,
            developer: true,
            files: true,
            unsafe_code: true,
        }
    }
}
fn capability_allowed(rights: &Rights, operation: &str) -> bool {
    match operation {
        "run_code_unsafe" => {
            rights.developer && rights.unsafe_code && rights.read && rights.interact
        }
        "evaluate" => rights.developer && rights.read && rights.interact,
        "remote_file_upload" | "drop" => rights.files && rights.interact,
        "remote_screenshot" | "console_messages" | "network_requests" | "network_request"
        | "find" => rights.read,
        "hover" | "drag" | "fill_form" | "handle_dialog" | "emulate_media" | "resize_window"
        | "wait_for" => rights.interact,
        _ => false,
    }
}

impl Rights {
    pub fn allows(&self, tool: &str, operation: Option<&str>) -> bool {
        match tool {
            "browser_pages" | "browser_snapshot" | "browser_screenshot" => self.read,
            "browser_open" | "browser_back" | "browser_reload" => self.navigate,
            "browser_click"
            | "browser_fill"
            | "browser_press"
            | "browser_select_option"
            | "browser_close_page" => self.interact,
            "browser_capability" => capability_allowed(self, operation.unwrap_or("")),
            _ => false,
        }
    }
    fn limited_by(&self, parent: &Self) -> Self {
        Self {
            read: self.read && parent.read,
            navigate: self.navigate && parent.navigate,
            interact: self.interact && parent.interact,
            developer: self.developer && parent.developer,
            files: self.files && parent.files,
            unsafe_code: self.unsafe_code && parent.unsafe_code,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TabRights {
    pub page_id: String,
    pub rights: Rights,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: String,
    pub label: String,
    pub rights: Rights,
    #[serde(default)]
    pub connection_armed: bool,
    #[serde(default = "default_auto_connect")]
    pub auto_connect: bool,
    #[serde(default)]
    pub tabs: Vec<TabRights>,
}
fn default_auto_connect() -> bool {
    true
}
impl Session {
    pub fn effective(&self, page_id: Option<&str>) -> Rights {
        page_id
            .and_then(|id| self.tabs.iter().find(|t| t.page_id == id))
            .map_or_else(
                || self.rights.clone(),
                |tab| tab.rights.limited_by(&self.rights),
            )
    }
}
/// Stored alongside managed sessions; edited by the operator like Internal tab policy.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserLeasePolicy {
    pub idle_close_enabled: bool,
    pub idle_timeout_seconds: u64,
}
impl Default for BrowserLeasePolicy {
    fn default() -> Self {
        let internal = crate::policy::TabPolicy::default();
        Self {
            idle_close_enabled: internal.idle_close_enabled,
            idle_timeout_seconds: internal.idle_timeout_seconds,
        }
    }
}
impl BrowserLeasePolicy {
    pub fn validate(&self) -> Result<(), StoreError> {
        crate::policy::TabPolicy {
            idle_timeout_seconds: self.idle_timeout_seconds,
            ..crate::policy::TabPolicy::default()
        }
        .validate()
        .map_err(|_| StoreError::Invalid)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub revision: i32,
    pub prompt_english: String,
    pub external_mcp_url: String,
    /// Owner-backed policy for the unnamed External connector, independent
    /// of the managed-session endpoint and its per-session/tab grants.
    /// Preserved across legacy administration updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_runtime_policy: Option<ExternalPolicy>,
    #[serde(default)]
    pub session_defaults: Rights,
    /// Global admission switch: agents may create sessions only after operator consent.
    #[serde(default)]
    pub agent_session_creation_enabled: bool,
    /// Server-generated Unix deadline for temporary five-minute creation admission.
    #[serde(default)]
    pub creation_window_until: Option<i64>,
    #[serde(default)]
    pub lease_policy: BrowserLeasePolicy,
    pub sessions: Vec<Session>,
}
impl Default for Configuration {
    fn default() -> Self {
        Self {
            revision: 1,
            prompt_english: GUIDANCE.into(),
            external_mcp_url: String::new(),
            external_runtime_policy: None,
            session_defaults: Rights::default(),
            agent_session_creation_enabled: false,
            creation_window_until: None,
            lease_policy: BrowserLeasePolicy::default(),
            sessions: vec![],
        }
    }
}
fn valid_session_guidance(value: &str) -> bool {
    value.is_ascii()
        && !value.trim().is_empty()
        && value.len() <= 8192
        && !value
            .chars()
            .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
}

impl Configuration {
    pub fn validate(&self) -> Result<(), StoreError> {
        // Existing unnamed connector and named-session policy remain separate.
        if let Some(policy) = &self.external_runtime_policy {
            policy.validate().map_err(|_| StoreError::Invalid)?;
        }
        self.lease_policy.validate()?;
        self.validate_metadata()?;
        self.validate_endpoint()?;
        self.validate_session_inventory()
    }

    fn validate_metadata(&self) -> Result<(), StoreError> {
        if self.revision < 1
            || !valid_session_guidance(&self.prompt_english)
            || self.sessions.len() > 64
            || self.creation_window_until.is_some_and(|until| until <= 0)
            || self.external_mcp_url.len() > 2048
            || serde_json::to_vec(self)
                .map_err(|_| StoreError::Invalid)?
                .len()
                > 1024 * 1024
        {
            return Err(StoreError::Invalid);
        }
        Ok(())
    }

    fn validate_endpoint(&self) -> Result<(), StoreError> {
        if !self.external_mcp_url.is_empty() {
            let url = url::Url::parse(&self.external_mcp_url).map_err(|_| StoreError::Invalid)?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err(StoreError::Invalid);
            }
        }
        Ok(())
    }

    fn valid_session_data(session: &Session) -> bool {
        session.id.starts_with("bs_")
            && session.id.len() <= 64
            && session
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !session.label.trim().is_empty()
            && session.label.len() <= 120
            && !session.label.chars().any(char::is_control)
            && session.tabs.len() <= 256
    }

    fn validate_session_inventory(&self) -> Result<(), StoreError> {
        let mut ids = std::collections::BTreeSet::new();
        for session in &self.sessions {
            if !Self::valid_session_data(session) || !ids.insert(session.id.as_str()) {
                return Err(StoreError::Invalid);
            }
            let mut tabs = std::collections::BTreeSet::new();
            for tab in &session.tabs {
                if !tab.page_id.starts_with("ext_")
                    || tab.page_id.len() > 80
                    || !tabs.insert(tab.page_id.as_str())
                {
                    return Err(StoreError::Invalid);
                }
            }
        }
        Ok(())
    }

    pub fn can_create_session(&self, now: i64) -> bool {
        self.agent_session_creation_enabled
            || self.creation_window_until.is_some_and(|until| now < until)
    }

    pub fn session(&self, id: &str) -> Result<&Session, StoreError> {
        self.sessions
            .iter()
            .find(|s| s.id == id)
            .ok_or(StoreError::NotFound)
    }
}
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("invalid Playwright configuration")]
    Invalid,
    #[error("Playwright configuration revision changed")]
    Conflict,
    #[error(
        "automatic Chrome connections are disabled for this session; enable automatic connections or permit one attempt"
    )]
    ConnectionNotArmed,
    #[error(
        "browser session creation is disabled; request MCP user approval or a five-minute creation window from Control Panel"
    )]
    CreationDenied,
    #[error("browser session not found")]
    NotFound,
    #[error(
        "Playwright session policy database is unavailable (connection, query, or migration failed)"
    )]
    Unavailable,
    #[error(
        "stored Playwright session policy JSON is malformed or incompatible; administrator repair required"
    )]
    StoredPayloadInvalid,
    #[error("stored Playwright session policy is invalid; administrator repair required")]
    StoredPolicyInvalid,
    #[error(
        "stored Playwright session policy revision is inconsistent; administrator repair required"
    )]
    StoredRevisionMismatch,
}
#[derive(Clone)]
pub enum Store {
    Postgres {
        pool: PgPool,
        initialized: Arc<Mutex<bool>>,
    },
    Sqlite(SqlitePool),
}
fn setting(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

struct StoredConfiguration {
    revision: i32,
    payload: String,
    lease: String,
}

impl StoredConfiguration {
    fn decode(self) -> Result<Configuration, StoreError> {
        let mut policy: Configuration =
            serde_json::from_str(&self.payload).map_err(|_| StoreError::StoredPayloadInvalid)?;
        policy.lease_policy =
            serde_json::from_str(&self.lease).map_err(|_| StoreError::StoredPayloadInvalid)?;
        policy
            .validate()
            .map_err(|_| StoreError::StoredPolicyInvalid)?;
        if policy.revision != self.revision {
            return Err(StoreError::StoredRevisionMismatch);
        }
        Ok(policy)
    }
}

struct PreparedReplacement {
    current: Configuration,
    old_revision: i32,
    json: String,
    lease_json: String,
}

impl PreparedReplacement {
    fn encode(current: Configuration, old_revision: i32) -> Result<Self, StoreError> {
        // Old Hand images reject unknown top-level fields. Lease policy is
        // held in a separate row but committed with the original revision.
        let mut value = serde_json::to_value(&current).map_err(|_| StoreError::Invalid)?;
        value
            .as_object_mut()
            .ok_or(StoreError::Invalid)?
            .remove("lease_policy");
        let json = serde_json::to_string(&value).map_err(|_| StoreError::Invalid)?;
        let lease_json =
            serde_json::to_string(&current.lease_policy).map_err(|_| StoreError::Invalid)?;
        Ok(Self {
            current,
            old_revision,
            json,
            lease_json,
        })
    }
}

impl Store {
    fn postgres_options(password: &str, port: u16) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass()
            .host(&setting("POSTGRES_HOST", "postgres"))
            .port(port)
            .username(&setting("POSTGRES_USERNAME", "postgres"))
            .password(password)
            .database(&setting("POSTGRES_DATABASE", "briareus"))
    }

    fn postgres_from_env() -> anyhow::Result<Self> {
        let password = setting("POSTGRES_PASSWORD", "");
        anyhow::ensure!(
            !password.is_empty(),
            "Playwright PostgreSQL password required"
        );
        let port: u16 = setting("POSTGRES_PORT", "5432").parse()?;
        // Never block Internal Chromium startup on managed policy storage.
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(Self::postgres_options(&password, port));
        Ok(Self::Postgres {
            pool,
            initialized: Arc::new(Mutex::new(false)),
        })
    }

    async fn sqlite_from_env() -> anyhow::Result<Self> {
        let path = setting("PLAYWRIGHT_SQLITE_PATH", "");
        anyhow::ensure!(!path.is_empty(), "explicit Playwright SQLite path required");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::raw_sql("CREATE TABLE IF NOT EXISTS playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool).await?;
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&Configuration::default())?)
            .execute(&pool).await?;
        Ok(Self::Sqlite(pool))
    }

    pub async fn from_env() -> anyhow::Result<Self> {
        match setting("PLAYWRIGHT_DATABASE_BACKEND", "postgresql").as_str() {
            "postgresql" => Self::postgres_from_env(),
            "sqlite" => Self::sqlite_from_env().await,
            _ => anyhow::bail!("invalid Playwright database backend"),
        }
    }
    async fn sqlite_schema(pool: &SqlitePool) -> Result<(), StoreError> {
        sqlx::raw_sql("CREATE TABLE IF NOT EXISTS playwright_lease_configuration (id INTEGER PRIMARY KEY CHECK(id=1), payload TEXT NOT NULL)")
            .execute(pool).await.map_err(|_| StoreError::Unavailable)?;
        sqlx::query("INSERT INTO playwright_lease_configuration(id,payload) VALUES(1,?1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&BrowserLeasePolicy::default()).map_err(|_| StoreError::Invalid)?)
            .execute(pool).await.map_err(|_| StoreError::Unavailable)?;
        Ok(())
    }

    async fn postgres_tables(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), StoreError> {
        sqlx::raw_sql(
            "CREATE SCHEMA IF NOT EXISTS playwright_hand; CREATE TABLE IF NOT EXISTS playwright_hand.configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL); CREATE TABLE IF NOT EXISTS playwright_hand.lease_configuration (id INTEGER PRIMARY KEY CHECK(id=1), payload TEXT NOT NULL)"
        ).execute(&mut **tx).await.map_err(|_| StoreError::Unavailable)?;
        Ok(())
    }

    async fn postgres_seed_configuration(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO playwright_hand.configuration(id,revision,payload) VALUES(1,1,$1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&Configuration::default()).map_err(|_| StoreError::Invalid)?)
            .execute(&mut **tx).await.map_err(|_| StoreError::Unavailable)?;
        Ok(())
    }

    async fn postgres_seed_lease(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO playwright_hand.lease_configuration(id,payload) VALUES(1,$1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&BrowserLeasePolicy::default()).map_err(|_| StoreError::Invalid)?)
            .execute(&mut **tx).await.map_err(|_| StoreError::Unavailable)?;
        Ok(())
    }

    async fn postgres_schema(pool: &PgPool) -> Result<(), StoreError> {
        let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
        sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736005)")
            .execute(&mut *tx)
            .await
            .map_err(|_| StoreError::Unavailable)?;
        Self::postgres_tables(&mut tx).await?;
        Self::postgres_seed_configuration(&mut tx).await?;
        Self::postgres_seed_lease(&mut tx).await?;
        tx.commit().await.map_err(|_| StoreError::Unavailable)
    }

    async fn ensure_schema(&self) -> Result<(), StoreError> {
        match self {
            Self::Postgres { pool, initialized } => {
                let mut ready = initialized.lock().await;
                if !*ready {
                    // Failure rolls back and retries on a later managed operation.
                    Self::postgres_schema(pool).await?;
                    *ready = true;
                }
            }
            Self::Sqlite(pool) => Self::sqlite_schema(pool).await?,
        }
        Ok(())
    }

    async fn stored_postgres(pool: &PgPool) -> Result<StoredConfiguration, StoreError> {
        let (revision, payload) =
            sqlx::query_as("SELECT revision,payload FROM playwright_hand.configuration WHERE id=1")
                .fetch_one(pool)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        let lease = sqlx::query_scalar(
            "SELECT payload FROM playwright_hand.lease_configuration WHERE id=1",
        )
        .fetch_one(pool)
        .await
        .map_err(|_| StoreError::Unavailable)?;
        Ok(StoredConfiguration {
            revision,
            payload,
            lease,
        })
    }

    async fn stored_sqlite(pool: &SqlitePool) -> Result<StoredConfiguration, StoreError> {
        let (revision, payload) =
            sqlx::query_as("SELECT revision,payload FROM playwright_configuration WHERE id=1")
                .fetch_one(pool)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        let lease =
            sqlx::query_scalar("SELECT payload FROM playwright_lease_configuration WHERE id=1")
                .fetch_one(pool)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        Ok(StoredConfiguration {
            revision,
            payload,
            lease,
        })
    }

    /// Read stored policy without triggering the one-time guidance upgrade.
    /// Decoding errors fail closed without leaking the raw policy payload.
    async fn read_stored(&self) -> Result<Configuration, StoreError> {
        self.ensure_schema().await?;
        let stored = match self {
            Self::Postgres { pool, .. } => Self::stored_postgres(pool).await?,
            Self::Sqlite(pool) => Self::stored_sqlite(pool).await?,
        };
        stored.decode()
    }

    pub async fn read(&self) -> Result<Configuration, StoreError> {
        let policy = self.read_stored().await?;
        if policy.prompt_english == PREVIOUS_BUILTIN_GUIDANCE {
            let mut upgraded = policy;
            upgraded.prompt_english = GUIDANCE.to_owned();
            // Revision-checked one-time migration: concurrent edits win rather
            // than being overwritten, and a failed write cannot claim success.
            return self.replace(upgraded).await;
        }
        Ok(policy)
    }

    async fn prepare_replacement(
        &self,
        next: Configuration,
    ) -> Result<PreparedReplacement, StoreError> {
        next.validate()?;
        self.ensure_schema().await?;
        let old_revision = next.revision;
        let mut current = next;
        // Older management clients omit transferred policy. Preserve it.
        if current.external_runtime_policy.is_none() {
            current.external_runtime_policy = self.read_stored().await?.external_runtime_policy;
        }
        current.validate()?;
        current.revision = current.revision.checked_add(1).ok_or(StoreError::Invalid)?;
        PreparedReplacement::encode(current, old_revision)
    }

    async fn postgres_update_config(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let updated = sqlx::query(
            "UPDATE playwright_hand.configuration SET revision=$1,payload=$2 WHERE id=1 AND revision=$3"
        ).bind(data.current.revision).bind(&data.json).bind(data.old_revision)
            .execute(&mut **tx).await.map_err(|_| StoreError::Unavailable)?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    async fn postgres_update_lease(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let updated =
            sqlx::query("UPDATE playwright_hand.lease_configuration SET payload=$1 WHERE id=1")
                .bind(&data.lease_json)
                .execute(&mut **tx)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Unavailable);
        }
        Ok(())
    }

    async fn postgres_replace(pool: &PgPool, data: &PreparedReplacement) -> Result<(), StoreError> {
        let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
        Self::postgres_update_config(&mut tx, data).await?;
        Self::postgres_update_lease(&mut tx, data).await?;
        tx.commit().await.map_err(|_| StoreError::Unavailable)
    }

    async fn sqlite_update_config(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let updated = sqlx::query(
            "UPDATE playwright_configuration SET revision=?1,payload=?2 WHERE id=1 AND revision=?3",
        )
        .bind(data.current.revision)
        .bind(&data.json)
        .bind(data.old_revision)
        .execute(&mut **tx)
        .await
        .map_err(|_| StoreError::Unavailable)?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    async fn sqlite_update_lease(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let updated =
            sqlx::query("UPDATE playwright_lease_configuration SET payload=?1 WHERE id=1")
                .bind(&data.lease_json)
                .execute(&mut **tx)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Unavailable);
        }
        Ok(())
    }

    async fn sqlite_replace(
        pool: &SqlitePool,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
        Self::sqlite_update_config(&mut tx, data).await?;
        Self::sqlite_update_lease(&mut tx, data).await?;
        tx.commit().await.map_err(|_| StoreError::Unavailable)
    }

    /// Update only the agent prompt. Retry a competing policy write without
    /// accepting the caller's stale rights or session configuration.
    pub async fn replace_prompt(&self, prompt: String) -> Result<Configuration, StoreError> {
        if !valid_session_guidance(&prompt) {
            return Err(StoreError::Invalid);
        }
        for _ in 0..16 {
            let mut current = self.read().await?;
            current.prompt_english = prompt.clone();
            match self.replace(current).await {
                Ok(saved) => return Ok(saved),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(StoreError::Conflict)
    }

    pub async fn replace(&self, next: Configuration) -> Result<Configuration, StoreError> {
        let data = self.prepare_replacement(next).await?;
        match self {
            Self::Postgres { pool, .. } => Self::postgres_replace(pool, &data).await?,
            Self::Sqlite(pool) => Self::sqlite_replace(pool, &data).await?,
        }
        Ok(data.current)
    }
    fn take_connect_arm(config: &mut Configuration, id: &str) -> Result<bool, StoreError> {
        let session = config
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        if session.auto_connect {
            return Ok(false);
        }
        if !session.connection_armed {
            return Err(StoreError::ConnectionNotArmed);
        }
        session.connection_armed = false;
        Ok(true)
    }

    pub async fn consume_connect_arm(&self, id: &str) -> Result<(), StoreError> {
        // Manual grants are consumed by revision-checked CAS. Automatic
        // sessions never modify storage simply for being eligible.
        for _ in 0..8 {
            let mut config = self.read().await?;
            if !Self::take_connect_arm(&mut config, id)? {
                return Ok(());
            }
            match self.replace(config).await {
                Ok(_) => return Ok(()),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(StoreError::Conflict)
    }

    /// Revision-checked, owner-managed external browser idle policy.
    pub async fn set_lease_policy(
        &self,
        revision: i32,
        lease_policy: BrowserLeasePolicy,
    ) -> Result<Configuration, StoreError> {
        lease_policy.validate()?;
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        current.lease_policy = lease_policy;
        self.replace(current).await
    }

    /// A named session creation grant is a server-owned global policy, not a per-session toggle.
    pub async fn set_creation_enabled(
        &self,
        revision: i32,
        enabled: bool,
    ) -> Result<Configuration, StoreError> {
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        current.agent_session_creation_enabled = enabled;
        current.creation_window_until = None;
        self.replace(current).await
    }

    pub async fn set_creation_window(
        &self,
        revision: i32,
        enable: bool,
        now: i64,
    ) -> Result<Configuration, StoreError> {
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        if current.agent_session_creation_enabled && enable {
            return Err(StoreError::Invalid);
        }
        current.creation_window_until = if enable {
            Some(now.checked_add(300).ok_or(StoreError::Invalid)?)
        } else {
            None
        };
        self.replace(current).await
    }

    pub async fn update_session(
        &self,
        id: &str,
        revision: i32,
        updated: Session,
    ) -> Result<Session, StoreError> {
        if updated.id != id {
            return Err(StoreError::Invalid);
        }
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        let existing = current
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        *existing = updated.clone();
        self.replace(current).await?;
        Ok(updated)
    }

    /// An exact-revision delete never modifies another session or a newer policy.
    pub async fn delete_session(&self, id: &str, revision: i32) -> Result<(), StoreError> {
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        let initial = current.sessions.len();
        current.sessions.retain(|session| session.id != id);
        if current.sessions.len() == initial {
            return Err(StoreError::NotFound);
        }
        self.replace(current).await?;
        Ok(())
    }

    pub async fn create_session(
        &self,
        label: String,
        requested: Option<Rights>,
    ) -> Result<Session, StoreError> {
        self.create_session_admitted(label, requested, false).await
    }

    fn validate_creation(config: &Configuration, elicited: bool) -> Result<(), StoreError> {
        if !elicited && !config.can_create_session(chrono::Utc::now().timestamp()) {
            return Err(StoreError::CreationDenied);
        }
        if config.sessions.len() >= 64 {
            return Err(StoreError::Invalid);
        }
        Ok(())
    }

    fn new_session(id: &str, label: &str, requested: Option<&Rights>, count: usize) -> Session {
        Session {
            id: id.into(),
            label: if label.trim().is_empty() {
                format!("Session {}", count + 1)
            } else {
                label.trim().into()
            },
            // Never silently narrow an explicitly admitted session through
            // an obsolete global default; per-session grants remain explicit.
            rights: requested.cloned().unwrap_or_default(),
            connection_armed: false,
            auto_connect: true,
            tabs: vec![],
        }
    }

    /// `elicited` is accepted only from validated MCP consent.
    pub async fn create_session_admitted(
        &self,
        label: String,
        requested: Option<Rights>,
        elicited: bool,
    ) -> Result<Session, StoreError> {
        if label.len() > 120 || label.chars().any(char::is_control) {
            return Err(StoreError::Invalid);
        }
        let id = format!("bs_{}", Uuid::new_v4().simple());
        for _ in 0..5 {
            let mut config = self.read().await?;
            Self::validate_creation(&config, elicited)?;
            let session = Self::new_session(&id, &label, requested.as_ref(), config.sessions.len());
            config.sessions.push(session.clone());
            match self.replace(config).await {
                Ok(_) => return Ok(session),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(StoreError::Conflict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn narrowed_session() -> Session {
        Session {
            id: "bs_123".into(),
            label: "One".into(),
            connection_armed: false,
            auto_connect: true,
            rights: Rights {
                developer: false,
                ..Rights::default()
            },
            tabs: vec![TabRights {
                page_id: "ext_a".into(),
                rights: Rights {
                    developer: true,
                    read: false,
                    ..Rights::default()
                },
            }],
        }
    }

    #[test]
    fn rights_are_bounded_by_session_grants() {
        let session = narrowed_session();
        assert!(!session.effective(Some("ext_a")).read);
        assert!(!session.effective(Some("ext_a")).developer);
        assert!(
            !session
                .effective(Some("ext_a"))
                .allows("browser_snapshot", None)
        );
        assert!(
            !session
                .effective(None)
                .allows("browser_capability", Some("run_code_unsafe"))
        );
    }
    #[test]
    fn external_lease_defaults_and_validation_follow_internal_browser_tab_policy() {
        let internal = crate::policy::TabPolicy::default();
        let lease = BrowserLeasePolicy::default();
        assert_eq!(lease.idle_close_enabled, internal.idle_close_enabled);
        assert_eq!(lease.idle_timeout_seconds, internal.idle_timeout_seconds);
        assert!(lease.validate().is_ok());
        let invalid = BrowserLeasePolicy {
            idle_timeout_seconds: 29,
            ..lease
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn invalid_config_and_duplicate_targets_rejected() {
        let mut c = Configuration::default();
        assert!(c.validate().is_ok());
        c.sessions.push(Session {
            id: "bs_a".into(),
            label: "A".into(),
            connection_armed: false,
            auto_connect: true,
            rights: Rights::default(),
            tabs: vec![],
        });
        c.sessions.push(c.sessions[0].clone());
        assert!(c.validate().is_err());
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;

    async fn seed_policy(pool: &SqlitePool, configuration: &Configuration) {
        sqlx::raw_sql(
            "CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)"
        ).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(configuration).unwrap())
            .execute(pool)
            .await
            .unwrap();
    }

    async fn memory_policy(configuration: Configuration) -> (Store, SqlitePool) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        seed_policy(&pool, &configuration).await;
        (Store::Sqlite(pool.clone()), pool)
    }

    async fn set_raw_payload(pool: &SqlitePool, payload: &str) {
        sqlx::query("UPDATE playwright_configuration SET payload=?1 WHERE id=1")
            .bind(payload)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn stored_raw_payload(pool: &SqlitePool) -> String {
        sqlx::query_scalar("SELECT payload FROM playwright_configuration WHERE id=1")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    fn legacy_lease_json() -> String {
        let mut legacy = serde_json::to_value(Configuration::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("lease_policy");
        legacy.to_string()
    }

    async fn legacy_lease_store() -> (Store, SqlitePool) {
        let (store, pool) = memory_policy(Configuration::default()).await;
        set_raw_payload(&pool, &legacy_lease_json()).await;
        (store, pool)
    }

    async fn file_policy(path: &std::path::Path, configuration: Configuration) -> SqlitePool {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .unwrap();
        seed_policy(&pool, &configuration).await;
        pool
    }

    fn legacy_external_runtime_json() -> serde_json::Value {
        serde_json::json!({
            "external_enabled": true,
            "external_mcp_url": "http://192.168.1.11:8931/mcp",
            "call_timeout_seconds": 300,
            "auto_disconnect_enabled": false,
            "idle_timeout_seconds": 300,
            "profile_dir_name": "Default",
            "extension_token_configured": false
        })
    }

    fn enabled_creation_policy() -> Configuration {
        Configuration {
            agent_session_creation_enabled: true,
            ..Configuration::default()
        }
    }

    async fn concurrent_session_editors(store: &Store) -> (Session, Session, Configuration) {
        let a = store.create_session("Agent A".into(), None).await.unwrap();
        let b = store.create_session("Agent B".into(), None).await.unwrap();
        assert_ne!(a.id, b.id);
        let mut first = store.read().await.unwrap();
        let mut stale = first.clone();
        first.prompt_english =
            "Use Internal Chromium unless explicitly instructed otherwise.".into();
        first.external_mcp_url = "http://127.0.0.1:8931/mcp".into();
        first.sessions[0].rights.interact = false;
        let written = store.replace(first).await.unwrap();
        assert_eq!(written.revision, 4);
        stale.sessions[0].rights.developer = true;
        assert!(matches!(
            store.replace(stale).await,
            Err(StoreError::Conflict)
        ));
        (a, b, written)
    }

    async fn assert_isolated_sessions(
        store: &Store,
        a: &Session,
        b: &Session,
        written: &Configuration,
    ) -> Configuration {
        let state = store.read().await.unwrap();
        assert!(!state.session(&a.id).unwrap().rights.interact);
        assert!(state.session(&b.id).unwrap().rights.interact);
        assert_eq!(state.prompt_english, written.prompt_english);
        state
    }

    async fn open_creation_window(store: &Store, now: i64) -> Configuration {
        let initial = store.read().await.unwrap();
        store
            .set_creation_window(initial.revision, true, now)
            .await
            .unwrap()
    }

    fn unreached_postgres_pool(port: u16) -> PgPool {
        PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(600))
            .connect_lazy_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(port)
                    .username("fixture")
                    .password("fixture")
                    .database("fixture"),
            )
    }

    async fn stored_lease_value(pool: &SqlitePool) -> BrowserLeasePolicy {
        let payload: String =
            sqlx::query_scalar("SELECT payload FROM playwright_lease_configuration WHERE id=1")
                .fetch_one(pool)
                .await
                .unwrap();
        serde_json::from_str(&payload).unwrap()
    }

    fn previous_guidance_config() -> Configuration {
        Configuration {
            prompt_english: PREVIOUS_BUILTIN_GUIDANCE.into(),
            ..Configuration::default()
        }
    }

    async fn assert_external_metadata_unchanged(store: &Store, expected: &serde_json::Value) {
        let config = store.read().await.unwrap();
        config.validate().unwrap();
        assert_eq!(
            serde_json::to_value(&config).unwrap()["external_runtime_policy"],
            *expected
        );
        let updated = store.replace(config).await.unwrap();
        assert_eq!(updated.revision, 2);
        let reread = store.read().await.unwrap();
        assert_eq!(
            serde_json::to_value(reread).unwrap()["external_runtime_policy"],
            *expected
        );
    }

    async fn assert_prompt_preserves_policy(
        store: &Store,
        original: Configuration,
        first: Configuration,
        second: Configuration,
    ) {
        assert_eq!(second.prompt_english, "Second browser guidance");
        assert_eq!(second.revision, first.revision + 1);
        assert_eq!(second.sessions, original.sessions);
        assert_eq!(
            second.agent_session_creation_enabled,
            original.agent_session_creation_enabled
        );
        assert_eq!(second.lease_policy, original.lease_policy);
        assert_prompt_validation_and_stale_policy(store, original).await;
    }

    async fn assert_prompt_validation_and_stale_policy(store: &Store, original: Configuration) {
        assert!(matches!(
            store.replace_prompt(String::new()).await,
            Err(StoreError::Invalid)
        ));
        let mut stale = original;
        stale.external_mcp_url = "http://localhost:9000/mcp".into();
        assert!(matches!(
            store.replace(stale).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            store.read().await.unwrap().prompt_english,
            "Second browser guidance"
        );
    }

    #[tokio::test]
    async fn prompt_write_needs_no_revision_and_preserves_session_policy() {
        let (store, pool) = memory_policy(enabled_creation_policy()).await;
        let original = store.read().await.unwrap();
        let first = store
            .replace_prompt("First browser guidance".into())
            .await
            .unwrap();
        let second = store
            .replace_prompt("Second browser guidance".into())
            .await
            .unwrap();
        assert_prompt_preserves_policy(&store, original, first, second).await;
        pool.close().await;
    }

    #[tokio::test]
    async fn sqlite_configuration_is_durable_revision_checked_and_session_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let filename = dir.path().join("playwright-policy.sqlite");
        let pool = file_policy(&filename, enabled_creation_policy()).await;
        let store = Store::Sqlite(pool.clone());
        let initial = store.read().await.unwrap();
        assert_eq!(initial.prompt_english, GUIDANCE);
        assert!(initial.sessions.is_empty());
        let (a, b, written) = concurrent_session_editors(&store).await;
        let state = assert_isolated_sessions(&store, &a, &b, &written).await;
        pool.close().await;
        let reopened = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&filename))
            .await
            .unwrap();
        assert_eq!(Store::Sqlite(reopened).read().await.unwrap(), state);
    }

    fn persisted_lease_policy() -> BrowserLeasePolicy {
        BrowserLeasePolicy {
            idle_close_enabled: true,
            idle_timeout_seconds: 7200,
        }
    }

    fn assert_other_fields_unchanged(before: &Configuration, after: &Configuration) {
        assert_eq!(after.prompt_english, before.prompt_english);
        assert_eq!(
            after.agent_session_creation_enabled,
            before.agent_session_creation_enabled
        );
        assert_eq!(after.sessions, before.sessions);
    }

    async fn stored_lease_revision(store: &Store) -> (Configuration, Configuration) {
        let before = store.read().await.unwrap();
        let revised = store
            .set_lease_policy(before.revision, persisted_lease_policy())
            .await
            .unwrap();
        (before, revised)
    }

    #[tokio::test]
    async fn lease_policy_is_revision_checked_persistent_and_independent() {
        let (store, _) = legacy_lease_store().await;
        let (before, revised) = stored_lease_revision(&store).await;
        assert_eq!(revised.lease_policy.idle_timeout_seconds, 7200);
        assert_eq!(revised.revision, before.revision + 1);
        let reread = store.read().await.unwrap();
        assert_eq!(reread.lease_policy, revised.lease_policy);
        assert_other_fields_unchanged(&before, &reread);
    }

    #[tokio::test]
    async fn lease_policy_rejects_stale_revision_and_invalid_duration() {
        let (store, _) = legacy_lease_store().await;
        let (before, revised) = stored_lease_revision(&store).await;
        assert!(matches!(
            store
                .set_lease_policy(before.revision, BrowserLeasePolicy::default())
                .await,
            Err(StoreError::Conflict)
        ));
        let invalid = BrowserLeasePolicy {
            idle_close_enabled: true,
            idle_timeout_seconds: 1,
        };
        assert!(matches!(
            store.set_lease_policy(revised.revision, invalid).await,
            Err(StoreError::Invalid)
        ));
    }

    #[tokio::test]
    async fn legacy_configuration_never_embeds_separate_lease_policy() {
        let (store, pool) = legacy_lease_store().await;
        let (initial, revised) = stored_lease_revision(&store).await;
        assert_eq!(revised.revision, initial.revision + 1);
        let payload = stored_raw_payload(&pool).await;
        assert!(
            !payload.contains("lease_policy"),
            "rollback to the previous strict Hand parser must remain possible"
        );
        assert_eq!(stored_lease_value(&pool).await, revised.lease_policy);
    }

    fn configured_unnamed_external() -> ExternalPolicy {
        ExternalPolicy {
            external_enabled: true,
            external_mcp_url: "http://127.0.0.1:7777/shared".into(),
            call_timeout_seconds: 91,
            auto_disconnect_enabled: false,
            idle_timeout_seconds: 300,
            profile_dir_name: "Default".into(),
            extension_token_configured: false,
        }
    }

    #[tokio::test]
    async fn named_endpoint_updates_preserve_unnamed_external_policy() {
        let unnamed = configured_unnamed_external();
        let initial = Configuration {
            external_mcp_url: "http://127.0.0.1:8888/named".into(),
            external_runtime_policy: Some(unnamed.clone()),
            ..Configuration::default()
        };
        let (store, _) = memory_policy(initial).await;
        let mut update = store.read().await.unwrap();
        update.external_mcp_url = "http://127.0.0.1:9999/new-named".into();
        update.external_runtime_policy = None; // Older management client.
        let saved = store.replace(update).await.unwrap();
        assert_eq!(saved.revision, 2);
        assert_eq!(saved.external_runtime_policy, Some(unnamed.clone()));
        assert_eq!(saved.external_mcp_url, "http://127.0.0.1:9999/new-named");
        assert_eq!(
            store.read().await.unwrap().external_runtime_policy,
            Some(unnamed)
        );
    }

    #[tokio::test]
    async fn default_creation_is_denied_until_global_switch_or_five_minute_window() {
        let (store, _) = memory_policy(Configuration::default()).await;
        assert!(matches!(
            store.create_session("denied".into(), None).await,
            Err(StoreError::CreationDenied)
        ));
        let now = chrono::Utc::now().timestamp();
        let initial = store.read().await.unwrap();
        assert!(!initial.can_create_session(now));
        let window = open_creation_window(&store, now).await;
        assert_eq!(window.creation_window_until, Some(now + 300));
        assert!(window.can_create_session(now + 299));
        assert!(!window.can_create_session(now + 300));
        assert!(matches!(
            store
                .set_creation_window(initial.revision, false, now)
                .await,
            Err(StoreError::Conflict)
        ));
    }

    #[tokio::test]
    async fn temporary_creation_window_can_be_revoked_without_granting_legacy_sessions() {
        let (store, _) = memory_policy(Configuration::default()).await;
        let now = chrono::Utc::now().timestamp();
        open_creation_window(&store, now).await;
        let session = store
            .create_session("in-window".into(), None)
            .await
            .unwrap();
        assert!(session.rights.unsafe_code && session.rights.developer && session.rights.files);
        let revision = store.read().await.unwrap().revision;
        let revoked = store
            .set_creation_window(revision, false, now)
            .await
            .unwrap();
        assert!(!revoked.can_create_session(now));
        assert!(matches!(
            store.create_session("denied".into(), None).await,
            Err(StoreError::CreationDenied)
        ));
    }

    #[tokio::test]
    async fn global_session_creation_switch_does_not_inherit_legacy_auto_connect() {
        let (store, _) = memory_policy(Configuration::default()).await;
        let original = store.read().await.unwrap();
        let enabled = store
            .set_creation_enabled(original.revision, true)
            .await
            .unwrap();
        assert!(enabled.agent_session_creation_enabled);
        assert!(enabled.creation_window_until.is_none());
        assert!(store.create_session("allowed".into(), None).await.is_ok());
        let revision = store.read().await.unwrap().revision;
        let stopped = store.set_creation_enabled(revision, false).await.unwrap();
        assert!(!stopped.can_create_session(chrono::Utc::now().timestamp()));
        assert!(matches!(
            store.create_session("still denied".into(), None).await,
            Err(StoreError::CreationDenied)
        ));
    }

    #[tokio::test]
    async fn prior_builtin_prompt_is_upgraded_exactly_once_without_overwriting_custom_guidance() {
        let (store, _) = memory_policy(previous_guidance_config()).await;
        let updated = store.read().await.unwrap();
        assert_eq!(updated.revision, 2);
        assert_eq!(updated.prompt_english, GUIDANCE);
        let unchanged = store.read().await.unwrap();
        assert_eq!(unchanged.revision, 2);
        let mut customized = unchanged;
        customized.prompt_english = "Explicitly selected custom session policy.".into();
        store.replace(customized).await.unwrap();
        let custom = store.read().await.unwrap();
        assert_eq!(
            custom.prompt_english,
            "Explicitly selected custom session policy."
        );
        assert_eq!(custom.revision, 3);
    }

    #[tokio::test]
    async fn stored_external_runtime_metadata_survives_legacy_config_reads_and_updates() {
        let dir = tempfile::tempdir().unwrap();
        let filename = dir.path().join("forward-compatible.sqlite");
        let pool = file_policy(&filename, Configuration::default()).await;
        let mut raw = serde_json::to_value(Configuration::default()).unwrap();
        raw["external_runtime_policy"] = legacy_external_runtime_json();
        set_raw_payload(&pool, &raw.to_string()).await;
        let store = Store::Sqlite(pool);
        assert_external_metadata_unchanged(&store, &raw["external_runtime_policy"]).await;
    }

    #[tokio::test]
    async fn malformed_and_inconsistent_stored_policies_fail_closed_without_data_loss() {
        let (store, pool) = memory_policy(Configuration::default()).await;
        set_raw_payload(&pool, "{not-json").await;
        assert!(matches!(
            store.read().await,
            Err(StoreError::StoredPayloadInvalid)
        ));
        assert_eq!(
            stored_raw_payload(&pool).await,
            "{not-json",
            "a failed read must never repair or erase the policy"
        );
        set_raw_payload(
            &pool,
            &serde_json::to_string(&Configuration::default()).unwrap(),
        )
        .await;
        assert!(store.read().await.is_ok());
    }

    #[tokio::test]
    async fn invalid_persisted_policy_stays_unavailable_instead_of_granting_default_access() {
        let (store, pool) = memory_policy(Configuration::default()).await;
        let bad = Configuration {
            prompt_english: String::new(),
            ..Configuration::default()
        };
        set_raw_payload(&pool, &serde_json::to_string(&bad).unwrap()).await;
        assert!(matches!(
            store.read().await,
            Err(StoreError::StoredPolicyInvalid)
        ));
    }

    #[tokio::test]
    async fn mismatched_persisted_revision_cannot_be_auto_repaired_on_read() {
        let (store, pool) = memory_policy(Configuration::default()).await;
        let inconsistent = Configuration {
            revision: 2,
            ..Configuration::default()
        };
        let raw = serde_json::to_string(&inconsistent).unwrap();
        set_raw_payload(&pool, &raw).await;
        assert!(matches!(
            store.read().await,
            Err(StoreError::StoredRevisionMismatch)
        ));
        assert_eq!(stored_raw_payload(&pool).await, raw);
    }

    #[tokio::test]
    async fn unreachable_postgres_remains_lazy_and_retries_without_cache_bypass() {
        // Only a released loopback port; no PostgreSQL or Docker required.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let store = Store::Postgres {
            pool: unreached_postgres_pool(port),
            initialized: Arc::new(Mutex::new(false)),
        };
        assert!(matches!(store.read().await, Err(StoreError::Unavailable)));
        assert!(matches!(store.read().await, Err(StoreError::Unavailable)));
    }

    #[test]
    fn non_english_prompt_is_rejected_at_management_boundary() {
        let configuration = Configuration {
            prompt_english: "Используй внутренний браузер".into(),
            ..Configuration::default()
        };
        assert!(matches!(configuration.validate(), Err(StoreError::Invalid)));
    }
}
