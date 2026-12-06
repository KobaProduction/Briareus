//! Durable runtime policies. Settings are not authorization caches.
use crate::{crypto::CredentialCipher, database::Database};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("invalid runtime policy: {0}")]
    Invalid(&'static str),
    #[error("runtime policy unavailable")]
    Storage,
    #[error("runtime policy revision changed")]
    Conflict,
}
fn storage(_: sqlx::Error) -> PolicyError {
    PolicyError::Storage
}
fn require(valid: bool, field: &'static str) -> Result<(), PolicyError> {
    if valid {
        Ok(())
    } else {
        Err(PolicyError::Invalid(field))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TerminalPolicy {
    pub max_concurrent_processes: i32,
    pub max_exec_timeout_seconds: i32,
    pub max_job_runtime_seconds: i32,
}
impl Default for TerminalPolicy {
    fn default() -> Self {
        Self {
            max_concurrent_processes: 16,
            max_exec_timeout_seconds: 21600,
            max_job_runtime_seconds: 43200,
        }
    }
}
impl TerminalPolicy {
    pub(crate) fn validate(&self) -> Result<(), PolicyError> {
        require(
            (1..=256).contains(&self.max_concurrent_processes),
            "max_concurrent_processes",
        )?;
        require(
            (1..=86400).contains(&self.max_exec_timeout_seconds),
            "max_exec_timeout_seconds",
        )?;
        require(
            (1..=604800).contains(&self.max_job_runtime_seconds),
            "max_job_runtime_seconds",
        )
    }
}

/// Empty pair selects the authenticated provider's default commit identity.
/// A configured pair changes only local commit metadata, never credentials.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CommitIdentity {
    pub name: String,
    pub email: String,
}
impl CommitIdentity {
    pub(crate) fn normalized(mut self) -> Result<Self, PolicyError> {
        self.name = self.name.trim().to_owned();
        self.email = self.email.trim().to_owned();
        let safe =
            |s: &str| !s.is_empty() && !s.chars().any(|c| c.is_control() || matches!(c, '<' | '>'));
        let valid_email = !self.email.chars().any(char::is_whitespace)
            && self.email.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty() && !domain.is_empty() && !domain.contains('@')
            });
        require(
            (self.name.is_empty() && self.email.is_empty())
                || (safe(&self.name)
                    && safe(&self.email)
                    && valid_email
                    && self.name.len() <= 256
                    && self.email.len() <= 320),
            "commit identity requires both a valid name and email, or two empty fields",
        )?;
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GitPolicy {
    pub local_first_guidance: bool,
    pub local_git_transport_enabled: bool,
    pub remote_source_mutations_enabled: bool,
    #[serde(default)]
    pub commit_identity: CommitIdentity,
}
impl Default for GitPolicy {
    fn default() -> Self {
        Self {
            local_first_guidance: true,
            local_git_transport_enabled: true,
            remote_source_mutations_enabled: false,
            commit_identity: CommitIdentity::default(),
        }
    }
}
#[derive(Clone, Copy)]
pub enum GitProvider {
    Github,
    Gitlab,
}

pub const GRAFANA_CATEGORIES: &[&str] = &[
    "API",
    "Admin",
    "Agent Observability",
    "Alerting",
    "Annotations",
    "Asserts",
    "Assistant",
    "Azure Monitor",
    "Cloud Logging",
    "CloudWatch",
    "Config",
    "Connection",
    "Dashboard",
    "Database Observability",
    "Datasources",
    "Docs",
    "Elasticsearch/OpenSearch",
    "Examples",
    "Graphite",
    "Incident",
    "InfluxDB",
    "Loki",
    "Navigation",
    "Notebook",
    "OnCall",
    "Plugins",
    "Prometheus",
    "Provisioning",
    "Pyroscope",
    "Quickwit",
    "Rendering",
    "RunPanelQuery",
    "SQL",
    "Search",
    "Snapshot",
    "Tempo",
    "User",
    "X-Ray",
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GrafanaPolicy {
    pub enabled_categories: Vec<String>,
    pub writes_enabled: bool,
    pub revision: i32,
}
impl GrafanaPolicy {
    pub(crate) fn normalized(mut self) -> Result<Self, PolicyError> {
        require(self.revision >= 1 && self.revision < i32::MAX, "revision")?;
        require(
            self.enabled_categories
                .iter()
                .all(|c| GRAFANA_CATEGORIES.contains(&c.as_str())),
            "enabled_categories",
        )?;
        self.enabled_categories.sort();
        require(
            !self.enabled_categories.windows(2).any(|v| v[0] == v[1]),
            "duplicate Grafana categories",
        )?;
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignozGrant {
    pub account_id: String,
    pub account_revision: String,
    pub test_notifications_enabled: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SignozPolicy {
    pub grants: Vec<SignozGrant>,
    pub revision: i32,
}
impl SignozPolicy {
    pub(crate) fn normalized(mut self) -> Result<Self, PolicyError> {
        require(self.revision >= 1 && self.revision < i32::MAX, "revision")?;
        require(self.grants.len() <= 256, "too many SigNoz grants")?;
        require(
            self.grants.iter().all(|g| {
                !g.account_id.is_empty()
                    && g.account_id.len() <= 256
                    && !g.account_revision.is_empty()
                    && g.account_revision.len() <= 128
            }),
            "invalid SigNoz grant",
        )?;
        self.grants.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        require(
            !self
                .grants
                .windows(2)
                .any(|w| w[0].account_id == w[1].account_id),
            "duplicate SigNoz account",
        )?;
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BrowserPolicy {
    pub external_enabled: bool,
    pub external_mcp_url: String,
    pub call_timeout_seconds: i32,
    pub auto_disconnect_enabled: bool,
    pub idle_timeout_seconds: i32,
    pub profile_dir_name: String,
    pub extension_token_configured: bool,
}
impl Default for BrowserPolicy {
    fn default() -> Self {
        Self {
            external_enabled: false,
            external_mcp_url: String::new(),
            call_timeout_seconds: 300,
            auto_disconnect_enabled: false,
            idle_timeout_seconds: 300,
            profile_dir_name: "Default".into(),
            extension_token_configured: false,
        }
    }
}
impl BrowserPolicy {
    pub(crate) fn normalized(mut self) -> Result<Self, PolicyError> {
        require(
            (1..=1800).contains(&self.call_timeout_seconds),
            "call_timeout_seconds",
        )?;
        require(
            (30..=86400).contains(&self.idle_timeout_seconds),
            "idle_timeout_seconds",
        )?;
        require(
            !self.profile_dir_name.is_empty() && self.profile_dir_name.chars().count() <= 128,
            "profile_dir_name",
        )?;
        self.profile_dir_name = self.profile_dir_name.trim().to_owned();
        if self.profile_dir_name.is_empty() {
            self.profile_dir_name = "Default".into();
        }
        self.external_mcp_url = self.external_mcp_url.trim().into();
        require(self.external_mcp_url.len() <= 2048, "external_mcp_url")?;
        if self.external_mcp_url.is_empty() {
            require(!self.external_enabled, "external browser MCP URL required")?;
        } else {
            let parsed = url::Url::parse(&self.external_mcp_url)
                .map_err(|_| PolicyError::Invalid("external_mcp_url"))?;
            require(
                matches!(parsed.scheme(), "http" | "https")
                    && parsed.host_str().is_some()
                    && parsed.username().is_empty()
                    && parsed.password().is_none()
                    && !parsed.authority().contains('@')
                    && parsed.fragment().is_none(),
                "external_mcp_url",
            )?;
        }
        Ok(self)
    }
}

#[derive(Serialize)]
pub struct BrowserLauncherPolicy {
    #[serde(flatten)]
    pub policy: BrowserPolicy,
    pub extension_token: Zeroizing<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuditPolicy {
    pub logging_enabled: bool,
    pub logging_capture_payloads: bool,
    pub logging_retention_days: i32,
    pub logging_max_records: i32,
    pub maintenance_interval_minutes: i32,
}
impl Default for AuditPolicy {
    fn default() -> Self {
        Self {
            logging_enabled: true,
            logging_capture_payloads: true,
            logging_retention_days: 30,
            logging_max_records: 10000,
            maintenance_interval_minutes: 60,
        }
    }
}
impl AuditPolicy {
    pub(crate) fn validate(&self) -> Result<(), PolicyError> {
        require(
            (1..=3650).contains(&self.logging_retention_days),
            "logging_retention_days",
        )?;
        require(
            (100..=1000000).contains(&self.logging_max_records),
            "logging_max_records",
        )?;
        require(
            (1..=1440).contains(&self.maintenance_interval_minutes),
            "maintenance_interval_minutes",
        )
    }
}

// Both database engines use positional $NNN binds. The statements are
// compile-time literals; only values are supplied by callers.
macro_rules! exec {
    ($db:expr,$sql:expr $(,$arg:expr)* $(,)?)=>{{
        match $db {
            Database::Postgres(p)=>sqlx::query($sql)$(.bind($arg))*.execute(p).await.map(|r|r.rows_affected()),
            Database::Sqlite(p)=>sqlx::query($sql)$(.bind($arg))*.execute(p).await.map(|r|r.rows_affected()),
        }.map_err(storage)
    }}
}
macro_rules! fetch {
    ($db:expr,$sql:expr) => {{
        match $db {
            Database::Postgres(p) => sqlx::query_as($sql).fetch_one(p).await,
            Database::Sqlite(p) => sqlx::query_as($sql).fetch_one(p).await,
        }
        .map_err(storage)
    }};
}
macro_rules! git_sql {
    ($p:expr,$before:literal,$after:literal) => {
        match $p {
            GitProvider::Github => concat!($before, "github_runtime_settings", $after),
            GitProvider::Gitlab => concat!($before, "gitlab_runtime_settings", $after),
        }
    };
}
#[derive(Clone)]
pub struct Policies {
    db: Database,
    cipher: CredentialCipher,
}
impl Policies {
    pub fn new(db: Database, cipher: CredentialCipher) -> Self {
        Self { db, cipher }
    }

    pub async fn terminal(&self) -> Result<TerminalPolicy, PolicyError> {
        exec!(
            &self.db,
            "INSERT INTO runtime_settings (id,terminal_max_concurrent_processes,terminal_max_exec_timeout_seconds,terminal_max_job_runtime_seconds) VALUES (1,16,21600,43200) ON CONFLICT (id) DO NOTHING"
        )?;
        let (max_concurrent_processes, max_exec_timeout_seconds, max_job_runtime_seconds) = fetch!(
            &self.db,
            "SELECT terminal_max_concurrent_processes,terminal_max_exec_timeout_seconds,terminal_max_job_runtime_seconds FROM runtime_settings WHERE id=1"
        )?;
        let p = TerminalPolicy {
            max_concurrent_processes,
            max_exec_timeout_seconds,
            max_job_runtime_seconds,
        };
        p.validate()?;
        Ok(p)
    }
    pub async fn set_terminal(&self, p: TerminalPolicy) -> Result<TerminalPolicy, PolicyError> {
        p.validate()?;
        exec!(
            &self.db,
            "INSERT INTO runtime_settings (id,terminal_max_concurrent_processes,terminal_max_exec_timeout_seconds,terminal_max_job_runtime_seconds) VALUES (1,$1,$2,$3) ON CONFLICT (id) DO UPDATE SET terminal_max_concurrent_processes=excluded.terminal_max_concurrent_processes,terminal_max_exec_timeout_seconds=excluded.terminal_max_exec_timeout_seconds,terminal_max_job_runtime_seconds=excluded.terminal_max_job_runtime_seconds",
            p.max_concurrent_processes,
            p.max_exec_timeout_seconds,
            p.max_job_runtime_seconds
        )?;
        Ok(p)
    }
    pub async fn git(&self, provider: GitProvider) -> Result<GitPolicy, PolicyError> {
        let sql = git_sql!(
            provider,
            "INSERT INTO ",
            " (id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled) VALUES (1,TRUE,TRUE,FALSE) ON CONFLICT(id) DO NOTHING"
        );
        exec!(&self.db, sql)?;
        let sql = git_sql!(
            provider,
            "SELECT local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email FROM ",
            " WHERE id=1"
        );
        let (
            local_first_guidance,
            local_git_transport_enabled,
            remote_source_mutations_enabled,
            name,
            email,
        ): (bool, bool, bool, Option<String>, Option<String>) = fetch!(&self.db, sql)?;
        let commit_identity = CommitIdentity {
            name: name.unwrap_or_default(),
            email: email.unwrap_or_default(),
        }
        .normalized()?;
        Ok(GitPolicy {
            local_first_guidance,
            local_git_transport_enabled,
            remote_source_mutations_enabled,
            commit_identity,
        })
    }
    pub async fn set_git(
        &self,
        provider: GitProvider,
        mut p: GitPolicy,
    ) -> Result<GitPolicy, PolicyError> {
        p.commit_identity = p.commit_identity.normalized()?;
        let sql = git_sql!(
            provider,
            "INSERT INTO ",
            " (id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email) VALUES (1,$1,$2,$3,$4,$5) ON CONFLICT(id) DO UPDATE SET local_first_guidance=excluded.local_first_guidance,local_git_transport_enabled=excluded.local_git_transport_enabled,remote_source_mutations_enabled=excluded.remote_source_mutations_enabled,commit_name=excluded.commit_name,commit_email=excluded.commit_email"
        );
        exec!(
            &self.db,
            sql,
            p.local_first_guidance,
            p.local_git_transport_enabled,
            p.remote_source_mutations_enabled,
            (!p.commit_identity.name.is_empty()).then_some(p.commit_identity.name.as_str()),
            (!p.commit_identity.email.is_empty()).then_some(p.commit_identity.email.as_str())
        )?;
        Ok(p)
    }
    pub async fn grafana(&self) -> Result<GrafanaPolicy, PolicyError> {
        // A missing policy is a failure, never an implicit allow.
        let (json, writes_enabled, revision): (String, bool, i32) = fetch!(
            &self.db,
            "SELECT enabled_categories_json,writes_enabled,revision FROM grafana_runtime_settings WHERE id=1"
        )?;
        GrafanaPolicy {
            enabled_categories: serde_json::from_str(&json).map_err(|_| PolicyError::Storage)?,
            writes_enabled,
            revision,
        }
        .normalized()
    }
    pub async fn set_grafana(&self, p: GrafanaPolicy) -> Result<GrafanaPolicy, PolicyError> {
        let mut p = p.normalized()?;
        let json =
            serde_json::to_string(&p.enabled_categories).map_err(|_| PolicyError::Storage)?;
        let changed = exec!(
            &self.db,
            "UPDATE grafana_runtime_settings SET enabled_categories_json=$1,writes_enabled=$2,revision=revision+1 WHERE id=1 AND revision=$3",
            &json,
            p.writes_enabled,
            p.revision
        )?;
        if changed != 1 {
            return Err(PolicyError::Conflict);
        }
        p.revision += 1;
        Ok(p)
    }
    pub async fn signoz(&self) -> Result<SignozPolicy, PolicyError> {
        let (grants, revision): (String, i32) = fetch!(
            &self.db,
            "SELECT grants_json,revision FROM signoz_runtime_settings WHERE id=1"
        )?;
        SignozPolicy {
            grants: serde_json::from_str(&grants).map_err(|_| PolicyError::Storage)?,
            revision,
        }
        .normalized()
    }
    pub async fn set_signoz(&self, p: SignozPolicy) -> Result<SignozPolicy, PolicyError> {
        let mut p = p.normalized()?;
        let grants = serde_json::to_string(&p.grants).map_err(|_| PolicyError::Storage)?;
        let changed = exec!(
            &self.db,
            "UPDATE signoz_runtime_settings SET grants_json=$1,revision=revision+1 WHERE id=1 AND revision=$2",
            &grants,
            p.revision
        )?;
        if changed != 1 {
            return Err(PolicyError::Conflict);
        }
        p.revision += 1;
        Ok(p)
    }
    async fn browser_row(&self) -> Result<(BrowserPolicy, String), PolicyError> {
        exec!(
            &self.db,
            "INSERT INTO browser_runtime_settings(id,external_enabled,external_mcp_url,call_timeout_seconds,auto_disconnect_enabled,idle_timeout_seconds,profile_dir_name,encrypted_extension_token) VALUES(1,FALSE,'',300,FALSE,300,'Default','') ON CONFLICT(id) DO NOTHING"
        )?;
        let (
            external_enabled,
            external_mcp_url,
            call_timeout_seconds,
            auto_disconnect_enabled,
            idle_timeout_seconds,
            profile_dir_name,
            encrypted,
        ): (bool, String, i32, bool, i32, String, String) = fetch!(
            &self.db,
            "SELECT external_enabled,external_mcp_url,call_timeout_seconds,auto_disconnect_enabled,idle_timeout_seconds,profile_dir_name,encrypted_extension_token FROM browser_runtime_settings WHERE id=1"
        )?;
        let p = BrowserPolicy {
            external_enabled,
            external_mcp_url,
            call_timeout_seconds,
            auto_disconnect_enabled,
            idle_timeout_seconds,
            profile_dir_name,
            extension_token_configured: !encrypted.is_empty(),
        }
        .normalized()?;
        Ok((p, encrypted))
    }
    pub async fn browser(&self) -> Result<BrowserPolicy, PolicyError> {
        Ok(self.browser_row().await?.0)
    }
    pub async fn browser_launcher(&self) -> Result<BrowserLauncherPolicy, PolicyError> {
        let (policy, encrypted) = self.browser_row().await?;
        let extension_token = if encrypted.is_empty() {
            Zeroizing::new(String::new())
        } else {
            self.cipher
                .decrypt(&encrypted)
                .map_err(|_| PolicyError::Storage)?
        };
        Ok(BrowserLauncherPolicy {
            policy,
            extension_token,
        })
    }
    pub async fn set_browser(
        &self,
        p: BrowserPolicy,
        token: Option<&str>,
        clear: bool,
    ) -> Result<BrowserPolicy, PolicyError> {
        let p = p.normalized()?;
        let encrypted = if clear {
            Some(String::new())
        } else {
            token
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| self.cipher.encrypt(s))
        };
        exec!(
            &self.db,
            "INSERT INTO browser_runtime_settings(id,external_enabled,external_mcp_url,call_timeout_seconds,auto_disconnect_enabled,idle_timeout_seconds,profile_dir_name,encrypted_extension_token) VALUES(1,$1,$2,$3,$4,$5,$6,COALESCE($7,'')) ON CONFLICT(id) DO UPDATE SET external_enabled=excluded.external_enabled,external_mcp_url=excluded.external_mcp_url,call_timeout_seconds=excluded.call_timeout_seconds,auto_disconnect_enabled=excluded.auto_disconnect_enabled,idle_timeout_seconds=excluded.idle_timeout_seconds,profile_dir_name=excluded.profile_dir_name,encrypted_extension_token=COALESCE($7,browser_runtime_settings.encrypted_extension_token)",
            p.external_enabled,
            &p.external_mcp_url,
            p.call_timeout_seconds,
            p.auto_disconnect_enabled,
            p.idle_timeout_seconds,
            &p.profile_dir_name,
            encrypted.as_deref()
        )?;
        self.browser().await
    }
    pub async fn audit(&self) -> Result<AuditPolicy, PolicyError> {
        exec!(
            &self.db,
            "INSERT INTO management_config(id,logging_enabled,logging_capture_payloads,logging_retention_days,logging_max_records,maintenance_interval_minutes) VALUES(1,TRUE,TRUE,30,10000,60) ON CONFLICT(id) DO NOTHING"
        )?;
        let (
            logging_enabled,
            logging_capture_payloads,
            logging_retention_days,
            logging_max_records,
            maintenance_interval_minutes,
        ) = fetch!(
            &self.db,
            "SELECT logging_enabled,logging_capture_payloads,logging_retention_days,logging_max_records,maintenance_interval_minutes FROM management_config WHERE id=1"
        )?;
        let p = AuditPolicy {
            logging_enabled,
            logging_capture_payloads,
            logging_retention_days,
            logging_max_records,
            maintenance_interval_minutes,
        };
        p.validate()?;
        Ok(p)
    }
    pub async fn set_audit(&self, p: AuditPolicy) -> Result<AuditPolicy, PolicyError> {
        p.validate()?;
        exec!(
            &self.db,
            "INSERT INTO management_config(id,logging_enabled,logging_capture_payloads,logging_retention_days,logging_max_records,maintenance_interval_minutes) VALUES(1,$1,$2,$3,$4,$5) ON CONFLICT(id) DO UPDATE SET logging_enabled=excluded.logging_enabled,logging_capture_payloads=excluded.logging_capture_payloads,logging_retention_days=excluded.logging_retention_days,logging_max_records=excluded.logging_max_records,maintenance_interval_minutes=excluded.maintenance_interval_minutes",
            p.logging_enabled,
            p.logging_capture_payloads,
            p.logging_retention_days,
            p.logging_max_records,
            p.maintenance_interval_minutes
        )?;
        Ok(p)
    }
}
