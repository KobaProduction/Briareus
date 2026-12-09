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
            "browser_capability" => match operation.unwrap_or("") {
                "run_code_unsafe" => {
                    self.developer && self.unsafe_code && self.read && self.interact
                }
                "evaluate" => self.developer && self.read && self.interact,
                "remote_file_upload" | "drop" => self.files && self.interact,
                "remote_screenshot" | "console_messages" | "network_requests"
                | "network_request" | "find" => self.read,
                "hover" | "drag" | "fill_form" | "handle_dialog" | "emulate_media"
                | "resize_window" | "wait_for" => self.interact,
                _ => false,
            },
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
            || !self.prompt_english.is_ascii()
            || self.prompt_english.trim().is_empty()
            || self.prompt_english.len() > 8192
            || self
                .prompt_english
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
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
impl Store {
    pub async fn from_env() -> anyhow::Result<Self> {
        let value = |k: &str, d: &str| env::var(k).unwrap_or_else(|_| d.into());
        match value("PLAYWRIGHT_DATABASE_BACKEND", "postgresql").as_str() {
            "postgresql" => {
                let password = value("POSTGRES_PASSWORD", "");
                anyhow::ensure!(
                    !password.is_empty(),
                    "Playwright PostgreSQL password required"
                );
                let port: u16 = value("POSTGRES_PORT", "5432").parse()?;
                // Internal Chromium and the legacy External transport must not
                // depend on the session policy database being reachable. The
                // pool and schema are initialized on the first *managed*
                // operation; that operation fails closed if storage is down.
                let pool = PgPoolOptions::new()
                    .max_connections(4)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_lazy_with(
                        PgConnectOptions::new_without_pgpass()
                            .host(&value("POSTGRES_HOST", "postgres"))
                            .port(port)
                            .username(&value("POSTGRES_USERNAME", "postgres"))
                            .password(&password)
                            .database(&value("POSTGRES_DATABASE", "briareus")),
                    );
                Ok(Self::Postgres {
                    pool,
                    initialized: Arc::new(Mutex::new(false)),
                })
            }
            "sqlite" => {
                let path = value("PLAYWRIGHT_SQLITE_PATH", "");
                anyhow::ensure!(!path.is_empty(), "explicit Playwright SQLite path required");
                let pool = SqlitePoolOptions::new()
                    .max_connections(1)
                    .connect_with(
                        SqliteConnectOptions::new()
                            .filename(path)
                            .create_if_missing(true)
                            .busy_timeout(Duration::from_secs(5)),
                    )
                    .await?;
                sqlx::raw_sql("CREATE TABLE IF NOT EXISTS playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)").execute(&pool).await?;
                sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1) ON CONFLICT(id) DO NOTHING")
                    .bind(serde_json::to_string(&Configuration::default())?).execute(&pool).await?;
                Ok(Self::Sqlite(pool))
            }
            _ => anyhow::bail!("invalid Playwright database backend"),
        }
    }
    async fn ensure_schema(&self) -> Result<(), StoreError> {
        let Self::Postgres { pool, initialized } = self else {
            // SQLite fixtures create the base table themselves. Initialize
            // the isolated lease owner record here for test compatibility.
            if let Self::Sqlite(pool) = self {
                sqlx::raw_sql("CREATE TABLE IF NOT EXISTS playwright_lease_configuration (id INTEGER PRIMARY KEY CHECK(id=1), payload TEXT NOT NULL)")
                    .execute(pool).await.map_err(|_| StoreError::Unavailable)?;
                sqlx::query("INSERT INTO playwright_lease_configuration(id,payload) VALUES(1,?1) ON CONFLICT(id) DO NOTHING")
                    .bind(serde_json::to_string(&BrowserLeasePolicy::default()).map_err(|_| StoreError::Invalid)?)
                    .execute(pool).await.map_err(|_| StoreError::Unavailable)?;
            }
            return Ok(());
        };
        let mut ready = initialized.lock().await;
        if *ready {
            return Ok(());
        }
        // A failed attempt leaves the flag false and the transaction rolled
        // back. The next managed request may retry when PostgreSQL recovers;
        // it cannot turn missing or invalid policy into a permissive default.
        let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
        sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736005)")
            .execute(&mut *tx)
            .await
            .map_err(|_| StoreError::Unavailable)?;
        sqlx::raw_sql(
            "CREATE SCHEMA IF NOT EXISTS playwright_hand; CREATE TABLE IF NOT EXISTS playwright_hand.configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL); CREATE TABLE IF NOT EXISTS playwright_hand.lease_configuration (id INTEGER PRIMARY KEY CHECK(id=1), payload TEXT NOT NULL)",
        )
        .execute(&mut *tx)
        .await
        .map_err(|_| StoreError::Unavailable)?;
        sqlx::query("INSERT INTO playwright_hand.configuration(id,revision,payload) VALUES(1,1,$1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&Configuration::default()).map_err(|_| StoreError::Invalid)?)
            .execute(&mut *tx)
            .await
            .map_err(|_| StoreError::Unavailable)?;
        sqlx::query("INSERT INTO playwright_hand.lease_configuration(id,payload) VALUES(1,$1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&BrowserLeasePolicy::default()).map_err(|_| StoreError::Invalid)?)
            .execute(&mut *tx)
            .await
            .map_err(|_| StoreError::Unavailable)?;
        tx.commit().await.map_err(|_| StoreError::Unavailable)?;
        *ready = true;
        Ok(())
    }

    /// Read the stored policy without triggering the one-time guidance upgrade.
    /// A policy write may need this to preserve unrelated owner-owned fields;
    /// using the public read() there would recursively invoke replace().
    async fn read_stored(&self) -> Result<Configuration, StoreError> {
        self.ensure_schema().await?;
        let (revision, payload): (i32, String) = match self {
            Self::Postgres { pool, .. } => {
                sqlx::query_as(
                    "SELECT revision,payload FROM playwright_hand.configuration WHERE id=1",
                )
                .fetch_one(pool)
                .await
            }
            Self::Sqlite(pool) => {
                sqlx::query_as("SELECT revision,payload FROM playwright_configuration WHERE id=1")
                    .fetch_one(pool)
                    .await
            }
        }
        .map_err(|_| StoreError::Unavailable)?;
        // Never log, return or export the raw policy payload. Report
        // a fixed, actionable stage and deny managed operations if it cannot
        // be decoded or validated; Internal Chromium remains independent.
        let mut policy: Configuration =
            serde_json::from_str(&payload).map_err(|_| StoreError::StoredPayloadInvalid)?;
        let lease_payload: String = match self {
            Self::Postgres { pool, .. } => {
                sqlx::query_scalar(
                    "SELECT payload FROM playwright_hand.lease_configuration WHERE id=1",
                )
                .fetch_one(pool)
                .await
            }
            Self::Sqlite(pool) => {
                sqlx::query_scalar("SELECT payload FROM playwright_lease_configuration WHERE id=1")
                    .fetch_one(pool)
                    .await
            }
        }
        .map_err(|_| StoreError::Unavailable)?;
        policy.lease_policy =
            serde_json::from_str(&lease_payload).map_err(|_| StoreError::StoredPayloadInvalid)?;
        policy
            .validate()
            .map_err(|_| StoreError::StoredPolicyInvalid)?;
        if policy.revision != revision {
            return Err(StoreError::StoredRevisionMismatch);
        }
        Ok(policy)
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

    pub async fn replace(&self, next: Configuration) -> Result<Configuration, StoreError> {
        next.validate()?;
        self.ensure_schema().await?;
        let old_rev = next.revision;
        let mut current = next;
        // Older management clients omit the newly transferred unnamed
        // External policy. Do not silently erase that authoritative policy
        // when they change only managed sessions or their separate endpoint.
        if current.external_runtime_policy.is_none() {
            current.external_runtime_policy = self.read_stored().await?.external_runtime_policy;
        }
        current.validate()?;
        current.revision = current.revision.checked_add(1).ok_or(StoreError::Invalid)?;
        // Preserve the original strict V1 configuration JSON for safe rollback.
        // Old Hand images reject unknown top-level fields, so the new lease
        // policy lives in its own Hand-owned table, updated in the same SQL
        // transaction as the existing revision-checked configuration.
        let mut value = serde_json::to_value(&current).map_err(|_| StoreError::Invalid)?;
        value
            .as_object_mut()
            .ok_or(StoreError::Invalid)?
            .remove("lease_policy");
        let json = serde_json::to_string(&value).map_err(|_| StoreError::Invalid)?;
        let lease_json =
            serde_json::to_string(&current.lease_policy).map_err(|_| StoreError::Invalid)?;
        match self {
            Self::Postgres { pool, .. } => {
                let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
                let updated = sqlx::query(
                    "UPDATE playwright_hand.configuration SET revision=$1,payload=$2 WHERE id=1 AND revision=$3",
                )
                .bind(current.revision)
                .bind(&json)
                .bind(old_rev)
                .execute(&mut *tx).await.map_err(|_| StoreError::Unavailable)?;
                if updated.rows_affected() != 1 {
                    return Err(StoreError::Conflict);
                }
                let lease_updated = sqlx::query(
                    "UPDATE playwright_hand.lease_configuration SET payload=$1 WHERE id=1",
                )
                .bind(&lease_json)
                .execute(&mut *tx)
                .await
                .map_err(|_| StoreError::Unavailable)?;
                if lease_updated.rows_affected() != 1 {
                    return Err(StoreError::Unavailable);
                }
                tx.commit().await.map_err(|_| StoreError::Unavailable)?;
            }
            Self::Sqlite(pool) => {
                let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
                let updated = sqlx::query(
                    "UPDATE playwright_configuration SET revision=?1,payload=?2 WHERE id=1 AND revision=?3",
                )
                .bind(current.revision)
                .bind(&json)
                .bind(old_rev)
                .execute(&mut *tx).await.map_err(|_| StoreError::Unavailable)?;
                if updated.rows_affected() != 1 {
                    return Err(StoreError::Conflict);
                }
                let lease_updated =
                    sqlx::query("UPDATE playwright_lease_configuration SET payload=?1 WHERE id=1")
                        .bind(&lease_json)
                        .execute(&mut *tx)
                        .await
                        .map_err(|_| StoreError::Unavailable)?;
                if lease_updated.rows_affected() != 1 {
                    return Err(StoreError::Unavailable);
                }
                tx.commit().await.map_err(|_| StoreError::Unavailable)?;
            }
        }
        Ok(current)
    }
    pub async fn consume_connect_arm(&self, id: &str) -> Result<(), StoreError> {
        // Automatic sessions may initialize an upstream client on demand.
        // Manual sessions require and consume a single stored operator grant.
        for _ in 0..8 {
            let mut config = self.read().await?;
            let session = config
                .sessions
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or(StoreError::NotFound)?;
            if session.auto_connect {
                return Ok(());
            }
            if !session.connection_armed {
                return Err(StoreError::ConnectionNotArmed);
            }
            session.connection_armed = false;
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

    /// `elicited` is accepted only from a validated MCP client consent round-trip.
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
            let mut configuration = self.read().await?;
            if !elicited && !configuration.can_create_session(chrono::Utc::now().timestamp()) {
                return Err(StoreError::CreationDenied);
            }
            if configuration.sessions.len() >= 64 {
                return Err(StoreError::Invalid);
            }
            // A previously saved restrictive global default must not narrow new sessions.
            // New sessions start with all capabilities; admins restrict each session explicitly.
            let rights = requested.clone().unwrap_or_default();
            let session = Session {
                id: id.clone(),
                label: if label.trim().is_empty() {
                    format!("Session {}", configuration.sessions.len() + 1)
                } else {
                    label.trim().to_owned()
                },
                rights,
                connection_armed: false,
                auto_connect: true,
                tabs: vec![],
            };
            configuration.sessions.push(session.clone());
            match self.replace(configuration).await {
                Ok(_) => return Ok(session),
                Err(StoreError::Conflict) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(StoreError::Conflict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rights_are_bounded_by_session_grants() {
        let s = Session {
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
        };
        assert!(!s.effective(Some("ext_a")).read);
        assert!(!s.effective(Some("ext_a")).developer);
        assert!(!s.effective(Some("ext_a")).allows("browser_snapshot", None));
        assert!(
            !s.effective(None)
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

    #[tokio::test]
    async fn sqlite_configuration_is_durable_revision_checked_and_session_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let filename = dir.path().join("playwright-policy.sqlite");
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&filename)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(
                serde_json::to_string(&Configuration {
                    agent_session_creation_enabled: true,
                    ..Configuration::default()
                })
                .unwrap(),
            )
            .execute(&pool)
            .await
            .unwrap();
        let store = Store::Sqlite(pool.clone());
        let initial = store.read().await.unwrap();
        assert_eq!(initial.prompt_english, GUIDANCE);
        assert!(initial.sessions.is_empty());
        let a = store.create_session("Agent A".into(), None).await.unwrap();
        let b = store.create_session("Agent B".into(), None).await.unwrap();
        assert_ne!(a.id, b.id);
        let mut editor1 = store.read().await.unwrap();
        let mut editor2 = editor1.clone();
        editor1.prompt_english =
            "Use Internal Chromium unless explicitly instructed otherwise.".into();
        editor1.external_mcp_url = "http://127.0.0.1:8931/mcp".into();
        editor1.sessions[0].rights.interact = false;
        let written = store.replace(editor1).await.unwrap();
        assert_eq!(written.revision, 4);
        editor2.sessions[0].rights.developer = true;
        assert!(matches!(
            store.replace(editor2).await,
            Err(StoreError::Conflict)
        ));
        let state = store.read().await.unwrap();
        assert!(!state.session(&a.id).unwrap().rights.interact);
        assert!(state.session(&b.id).unwrap().rights.interact);
        assert_eq!(state.prompt_english, written.prompt_english);
        pool.close().await;
        let again = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&filename))
            .await
            .unwrap();
        let restored = Store::Sqlite(again).read().await.unwrap();
        assert_eq!(restored, state);
    }

    #[tokio::test]
    async fn lease_policy_is_revision_checked_persistent_and_independent() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        // Simulate an existing strict V1 payload without a lease_policy key.
        let mut legacy = serde_json::to_value(Configuration::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("lease_policy");
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&legacy).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let store = Store::Sqlite(pool);
        let before = store.read().await.unwrap();
        let revised = store
            .set_lease_policy(
                before.revision,
                BrowserLeasePolicy {
                    idle_close_enabled: true,
                    idle_timeout_seconds: 7200,
                },
            )
            .await
            .unwrap();
        assert_eq!(revised.lease_policy.idle_timeout_seconds, 7200);
        assert_eq!(revised.revision, before.revision + 1);
        assert!(matches!(
            store
                .set_lease_policy(before.revision, BrowserLeasePolicy::default())
                .await,
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            store
                .set_lease_policy(
                    revised.revision,
                    BrowserLeasePolicy {
                        idle_close_enabled: true,
                        idle_timeout_seconds: 1
                    }
                )
                .await,
            Err(StoreError::Invalid)
        ));
        let reread = store.read().await.unwrap();
        assert_eq!(reread.lease_policy, revised.lease_policy);
        if let Store::Sqlite(pool) = &store {
            let legacy_payload: String =
                sqlx::query_scalar("SELECT payload FROM playwright_configuration WHERE id=1")
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert!(
                !legacy_payload.contains("lease_policy"),
                "rollback to the previous strict Hand parser must remain possible"
            );
            let saved_lease: String =
                sqlx::query_scalar("SELECT payload FROM playwright_lease_configuration WHERE id=1")
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(
                serde_json::from_str::<BrowserLeasePolicy>(&saved_lease).unwrap(),
                revised.lease_policy
            );
        }
        assert_eq!(reread.prompt_english, before.prompt_english);
        assert_eq!(
            reread.agent_session_creation_enabled,
            before.agent_session_creation_enabled
        );
        assert_eq!(reread.sessions, before.sessions);
    }

    #[tokio::test]
    async fn named_endpoint_updates_preserve_unnamed_external_policy() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let unnamed = ExternalPolicy {
            external_enabled: true,
            external_mcp_url: "http://127.0.0.1:7777/shared".into(),
            call_timeout_seconds: 91,
            auto_disconnect_enabled: false,
            idle_timeout_seconds: 300,
            profile_dir_name: "Default".into(),
            extension_token_configured: false,
        };
        let original = Configuration {
            external_mcp_url: "http://127.0.0.1:8888/named".into(),
            external_runtime_policy: Some(unnamed.clone()),
            ..Configuration::default()
        };
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&original).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let store = Store::Sqlite(pool);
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
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&Configuration::default()).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let store = Store::Sqlite(pool);
        assert!(matches!(
            store.create_session("denied".into(), None).await,
            Err(StoreError::CreationDenied)
        ));
        let now = chrono::Utc::now().timestamp();
        let original = store.read().await.unwrap();
        assert!(!original.can_create_session(now));
        let window = store
            .set_creation_window(original.revision, true, now)
            .await
            .unwrap();
        assert_eq!(window.creation_window_until, Some(now + 300));
        assert!(window.can_create_session(now + 299));
        assert!(!window.can_create_session(now + 300));
        assert!(matches!(
            store
                .set_creation_window(original.revision, false, now)
                .await,
            Err(StoreError::Conflict)
        ));
        let session = store
            .create_session("in-window".into(), None)
            .await
            .unwrap();
        assert!(session.rights.unsafe_code && session.rights.developer && session.rights.files);
        let revoked = store
            .set_creation_window(store.read().await.unwrap().revision, false, now)
            .await
            .unwrap();
        assert!(!revoked.can_create_session(now));
        assert!(matches!(
            store.create_session("denied".into(), None).await,
            Err(StoreError::CreationDenied)
        ));
        let enabled = store
            .set_creation_enabled(revoked.revision, true)
            .await
            .unwrap();
        assert!(enabled.agent_session_creation_enabled);
        assert!(enabled.creation_window_until.is_none());
        assert!(store.create_session("allowed".into(), None).await.is_ok());
        let stopped = store
            .set_creation_enabled(store.read().await.unwrap().revision, false)
            .await
            .unwrap();
        assert!(!stopped.can_create_session(now));
        // Per-session auto_connect is legacy data, never a creation admission grant.
        assert!(matches!(
            store.create_session("still denied".into(), None).await,
            Err(StoreError::CreationDenied)
        ));
    }

    #[tokio::test]
    async fn prior_builtin_prompt_is_upgraded_exactly_once_without_overwriting_custom_guidance() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)").execute(&pool).await.unwrap();
        let prior = Configuration {
            prompt_english: PREVIOUS_BUILTIN_GUIDANCE.into(),
            ..Configuration::default()
        };
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&prior).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let store = Store::Sqlite(pool);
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
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(filename)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut raw = serde_json::to_value(Configuration::default()).unwrap();
        raw["external_runtime_policy"] = serde_json::json!({
            "external_enabled": true,
            "external_mcp_url": "http://192.168.1.11:8931/mcp",
            "call_timeout_seconds": 300,
            "auto_disconnect_enabled": false,
            "idle_timeout_seconds": 300,
            "profile_dir_name": "Default",
            "extension_token_configured": false
        });
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(raw.to_string())
            .execute(&pool)
            .await
            .unwrap();

        let store = Store::Sqlite(pool);
        let config = store.read().await.unwrap();
        config.validate().unwrap();
        assert_eq!(
            serde_json::to_value(&config).unwrap()["external_runtime_policy"],
            raw["external_runtime_policy"]
        );
        let updated = store.replace(config).await.unwrap();
        assert_eq!(updated.revision, 2);
        assert_eq!(
            serde_json::to_value(store.read().await.unwrap()).unwrap()["external_runtime_policy"],
            raw["external_runtime_policy"]
        );
    }

    #[tokio::test]
    async fn malformed_and_inconsistent_stored_policies_fail_closed_without_data_loss() {
        let dir = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(dir.path().join("invalid-policy.sqlite"))
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&Configuration::default()).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let store = Store::Sqlite(pool.clone());

        sqlx::query("UPDATE playwright_configuration SET payload=?1 WHERE id=1")
            .bind("{not-json")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            store.read().await,
            Err(StoreError::StoredPayloadInvalid)
        ));
        let retained: (String,) =
            sqlx::query_as("SELECT payload FROM playwright_configuration WHERE id=1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            retained.0, "{not-json",
            "a failed read must never repair or erase the policy"
        );

        let bad = Configuration {
            prompt_english: String::new(),
            ..Configuration::default()
        };
        sqlx::query("UPDATE playwright_configuration SET payload=?1 WHERE id=1")
            .bind(serde_json::to_string(&bad).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            store.read().await,
            Err(StoreError::StoredPolicyInvalid)
        ));

        let inconsistent = Configuration {
            revision: 2,
            ..Configuration::default()
        };
        sqlx::query("UPDATE playwright_configuration SET payload=?1 WHERE id=1")
            .bind(serde_json::to_string(&inconsistent).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            store.read().await,
            Err(StoreError::StoredRevisionMismatch)
        ));

        // No fallback grants were published. Restoring the original row
        // explicitly is the only way to recover the managed policy.
        sqlx::query("UPDATE playwright_configuration SET payload=?1 WHERE id=1")
            .bind(serde_json::to_string(&Configuration::default()).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        assert!(store.read().await.is_ok());
    }

    #[tokio::test]
    async fn unreachable_postgres_remains_lazy_and_retries_without_cache_bypass() {
        // Bind and release a distinct local port; no PostgreSQL or Docker is
        // required and the test cannot inspect production credentials.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(600))
            .connect_lazy_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(port)
                    .username("fixture")
                    .password("fixture")
                    .database("fixture"),
            );
        let store = Store::Postgres {
            pool,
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
