//! Playwright-owned browser session configuration. The panel is only an editor.
//! Every external action reads current grants from this store, never from a panel cache.
use crate::external::ExternalPolicy;
use serde::{Deserialize, Serialize};
use sqlx::{
    PgPool, SqlitePool,
    postgres::{PgConnectOptions, PgPoolOptions},
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::{env, time::Duration};
use thiserror::Error;
use uuid::Uuid;

pub const GUIDANCE: &str = "Use Briareus Internal Chromium by default. Use an External browser only when the user explicitly requests one. For External work, list available managed sessions first, select its session_id and reuse its existing tabs. Do not start a replacement session just because a tab is not visible. A named session is not an authorization to access unrelated Chrome groups. Refresh page snapshots after changing tabs.";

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
            developer: false,
            files: false,
            unsafe_code: false,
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
    pub tabs: Vec<TabRights>,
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
            sessions: vec![],
        }
    }
}
impl Configuration {
    pub fn validate(&self) -> Result<(), StoreError> {
        // The managed-session endpoint and the unnamed External connection
        // policy belong to different connectors. Neither overwrites the other.
        if let Some(policy) = &self.external_runtime_policy {
            policy.validate().map_err(|_| StoreError::Invalid)?;
        }
        if self.revision < 1
            || !self.prompt_english.is_ascii()
            || self.prompt_english.trim().is_empty()
            || self.prompt_english.len() > 8192
            || self
                .prompt_english
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
            || self.sessions.len() > 64
            || self.external_mcp_url.len() > 2048
            || serde_json::to_vec(self)
                .map_err(|_| StoreError::Invalid)?
                .len()
                > 1024 * 1024
        {
            return Err(StoreError::Invalid);
        }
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
        let mut ids = std::collections::BTreeSet::new();
        for session in &self.sessions {
            if !session.id.starts_with("bs_")
                || session.id.len() > 64
                || !session
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || session.label.trim().is_empty()
                || session.label.len() > 120
                || session.label.chars().any(char::is_control)
                || session.tabs.len() > 256
                || !ids.insert(session.id.as_str())
            {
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
    #[error("browser session not found")]
    NotFound,
    #[error("Playwright configuration storage unavailable")]
    Unavailable,
}
#[derive(Clone)]
pub enum Store {
    Postgres(PgPool),
    Sqlite(SqlitePool),
}
impl Store {
    pub async fn from_env() -> anyhow::Result<Self> {
        let value = |k: &str, d: &str| env::var(k).unwrap_or_else(|_| d.into());
        let store = match value("PLAYWRIGHT_DATABASE_BACKEND", "postgresql").as_str() {
            "postgresql" => {
                let password = value("POSTGRES_PASSWORD", "");
                anyhow::ensure!(
                    !password.is_empty(),
                    "Playwright PostgreSQL password required"
                );
                let port: u16 = value("POSTGRES_PORT", "5432").parse()?;
                let pool = PgPoolOptions::new()
                    .max_connections(4)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_with(
                        PgConnectOptions::new_without_pgpass()
                            .host(&value("POSTGRES_HOST", "postgres"))
                            .port(port)
                            .username(&value("POSTGRES_USERNAME", "postgres"))
                            .password(&password)
                            .database(&value("POSTGRES_DATABASE", "briareus")),
                    )
                    .await?;
                let mut tx = pool.begin().await?;
                sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736005)")
                    .execute(&mut *tx)
                    .await?;
                sqlx::raw_sql("CREATE SCHEMA IF NOT EXISTS playwright_hand; CREATE TABLE IF NOT EXISTS playwright_hand.configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)").execute(&mut *tx).await?;
                let default = Configuration::default();
                sqlx::query("INSERT INTO playwright_hand.configuration(id,revision,payload) VALUES(1,1,$1) ON CONFLICT(id) DO NOTHING")
                    .bind(serde_json::to_string(&default)?).execute(&mut *tx).await?;
                tx.commit().await?;
                Self::Postgres(pool)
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
                Self::Sqlite(pool)
            }
            _ => anyhow::bail!("invalid Playwright database backend"),
        };
        store
            .read()
            .await
            .map_err(|e| anyhow::anyhow!("Playwright configuration invalid: {e}"))?;
        Ok(store)
    }
    pub async fn read(&self) -> Result<Configuration, StoreError> {
        let result: (i32, String) = match self {
            Self::Postgres(p) => {
                sqlx::query_as(
                    "SELECT revision,payload FROM playwright_hand.configuration WHERE id=1",
                )
                .fetch_one(p)
                .await
            }
            Self::Sqlite(p) => {
                sqlx::query_as("SELECT revision,payload FROM playwright_configuration WHERE id=1")
                    .fetch_one(p)
                    .await
            }
        }
        .map_err(|_| StoreError::Unavailable)?;
        let policy: Configuration =
            serde_json::from_str(&result.1).map_err(|_| StoreError::Unavailable)?;
        policy.validate().map_err(|_| StoreError::Unavailable)?;
        if policy.revision != result.0 {
            return Err(StoreError::Unavailable);
        }
        Ok(policy)
    }
    pub async fn replace(&self, next: Configuration) -> Result<Configuration, StoreError> {
        let old_rev = next.revision;
        let mut current = next;
        // Older management clients omit the newly transferred unnamed
        // External policy. Do not silently erase that authoritative policy
        // when they change only managed sessions or their separate endpoint.
        if current.external_runtime_policy.is_none() {
            current.external_runtime_policy = self.read().await?.external_runtime_policy;
        }
        current.validate()?;
        current.revision = current.revision.checked_add(1).ok_or(StoreError::Invalid)?;
        let json = serde_json::to_string(&current).map_err(|_| StoreError::Unavailable)?;
        let affected=match self {
            Self::Postgres(p)=>sqlx::query("UPDATE playwright_hand.configuration SET revision=$1,payload=$2 WHERE id=1 AND revision=$3")
                .bind(current.revision).bind(&json).bind(old_rev).execute(p).await.map(|result|result.rows_affected()),
            Self::Sqlite(p)=>sqlx::query("UPDATE playwright_configuration SET revision=?1,payload=?2 WHERE id=1 AND revision=?3")
                .bind(current.revision).bind(&json).bind(old_rev).execute(p).await.map(|result|result.rows_affected()),
        }.map_err(|_|StoreError::Unavailable)?;
        if affected != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(current)
    }
    pub async fn create_session(
        &self,
        label: String,
        requested: Option<Rights>,
    ) -> Result<Session, StoreError> {
        if label.trim().is_empty() || label.len() > 120 || label.chars().any(char::is_control) {
            return Err(StoreError::Invalid);
        }
        let id = format!("bs_{}", Uuid::new_v4().simple());
        for _ in 0..5 {
            let mut configuration = self.read().await?;
            if configuration.sessions.len() >= 64 {
                return Err(StoreError::Invalid);
            }
            // Client requests cannot extend the administrator's default ceiling.
            let rights = requested.as_ref().map_or_else(
                || configuration.session_defaults.clone(),
                |asked| asked.limited_by(&configuration.session_defaults),
            );
            let session = Session {
                id: id.clone(),
                label: label.clone(),
                rights,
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
    fn invalid_config_and_duplicate_targets_rejected() {
        let mut c = Configuration::default();
        assert!(c.validate().is_ok());
        c.sessions.push(Session {
            id: "bs_a".into(),
            label: "A".into(),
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
            .bind(serde_json::to_string(&Configuration::default()).unwrap())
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

    #[test]
    fn non_english_prompt_is_rejected_at_management_boundary() {
        let configuration = Configuration {
            prompt_english: "Используй внутренний браузер".into(),
            ..Configuration::default()
        };
        assert!(matches!(configuration.validate(), Err(StoreError::Invalid)));
    }
}
