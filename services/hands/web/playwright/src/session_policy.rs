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
        "run_code_unsafe" => rights.unsafe_code && rights.can_evaluate(),
        "evaluate" => rights.can_evaluate(),
        "remote_file_upload" | "drop" => rights.files && rights.interact,
        "remote_screenshot" | "console_messages" | "network_requests" | "network_request"
        | "find" => rights.read,
        "hover" | "drag" | "fill_form" | "handle_dialog" | "emulate_media" | "resize_window"
        | "wait_for" => rights.interact,
        _ => false,
    }
}

impl Rights {
    fn can_evaluate(&self) -> bool {
        self.developer && self.read && self.interact
    }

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

mod database;
mod updates;

#[cfg(test)]
mod persistence_tests;
