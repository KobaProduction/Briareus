//! SQLx administration policy repository and controlled persistence.
use super::*;
use crate::{crypto::CredentialCipher, database::Database};

fn storage(_: sqlx::Error) -> PolicyError {
    PolicyError::Storage
}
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
type GitSettingsRow = (bool, bool, bool, Option<String>, Option<String>);
type BrowserSettingsRow = (bool, String, i32, bool, i32, String, String);

struct BrowserStorageRow {
    external_enabled: bool,
    external_mcp_url: String,
    call_timeout_seconds: i32,
    auto_disconnect_enabled: bool,
    idle_timeout_seconds: i32,
    profile_dir_name: String,
    encrypted_extension_token: String,
}

impl From<BrowserSettingsRow> for BrowserStorageRow {
    fn from(row: BrowserSettingsRow) -> Self {
        Self {
            external_enabled: row.0,
            external_mcp_url: row.1,
            call_timeout_seconds: row.2,
            auto_disconnect_enabled: row.3,
            idle_timeout_seconds: row.4,
            profile_dir_name: row.5,
            encrypted_extension_token: row.6,
        }
    }
}

impl GitPolicy {
    fn from_row(row: GitSettingsRow) -> Result<Self, PolicyError> {
        let (
            local_first_guidance,
            local_git_transport_enabled,
            remote_source_mutations_enabled,
            name,
            email,
        ) = row;
        let commit_identity = CommitIdentity {
            name: name.unwrap_or_default(),
            email: email.unwrap_or_default(),
        }
        .normalized()?;
        Ok(Self {
            local_first_guidance,
            local_git_transport_enabled,
            remote_source_mutations_enabled,
            commit_identity,
        })
    }
}

impl BrowserPolicy {
    fn from_row(row: BrowserSettingsRow) -> Result<(Self, String), PolicyError> {
        let row = BrowserStorageRow::from(row);
        let policy = Self {
            external_enabled: row.external_enabled,
            external_mcp_url: row.external_mcp_url,
            call_timeout_seconds: row.call_timeout_seconds,
            auto_disconnect_enabled: row.auto_disconnect_enabled,
            idle_timeout_seconds: row.idle_timeout_seconds,
            profile_dir_name: row.profile_dir_name,
            extension_token_configured: !row.encrypted_extension_token.is_empty(),
        }
        .normalized()?;
        Ok((policy, row.encrypted_extension_token))
    }
}

#[derive(Clone)]
pub struct Policies {
    db: Database,
    cipher: CredentialCipher,
}
impl Policies {
    pub(crate) fn resource_draft_database(&self) -> &Database {
        &self.db
    }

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
    async fn ensure_git_policy(&self, provider: GitProvider) -> Result<(), PolicyError> {
        let sql = git_sql!(
            provider,
            "INSERT INTO ",
            " (id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled) VALUES (1,TRUE,TRUE,FALSE) ON CONFLICT(id) DO NOTHING"
        );
        exec!(&self.db, sql)?;
        Ok(())
    }

    pub async fn git(&self, provider: GitProvider) -> Result<GitPolicy, PolicyError> {
        self.ensure_git_policy(provider).await?;
        let sql = git_sql!(
            provider,
            "SELECT local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email FROM ",
            " WHERE id=1"
        );
        let row: GitSettingsRow = fetch!(&self.db, sql)?;
        GitPolicy::from_row(row)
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
    async fn ensure_browser_policy(&self) -> Result<(), PolicyError> {
        exec!(
            &self.db,
            "INSERT INTO browser_runtime_settings(id,external_enabled,external_mcp_url,call_timeout_seconds,auto_disconnect_enabled,idle_timeout_seconds,profile_dir_name,encrypted_extension_token) VALUES(1,FALSE,'',300,FALSE,300,'Default','') ON CONFLICT(id) DO NOTHING"
        )?;
        Ok(())
    }

    async fn browser_row(&self) -> Result<(BrowserPolicy, String), PolicyError> {
        self.ensure_browser_policy().await?;
        let row: BrowserSettingsRow = fetch!(
            &self.db,
            "SELECT external_enabled,external_mcp_url,call_timeout_seconds,auto_disconnect_enabled,idle_timeout_seconds,profile_dir_name,encrypted_extension_token FROM browser_runtime_settings WHERE id=1"
        )?;
        BrowserPolicy::from_row(row)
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
    fn extension_token_update(&self, token: Option<&str>, clear: bool) -> Option<String> {
        if clear {
            return Some(String::new());
        }
        token
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| self.cipher.encrypt(value))
    }

    pub async fn set_browser(
        &self,
        policy: BrowserPolicy,
        token: Option<&str>,
        clear: bool,
    ) -> Result<BrowserPolicy, PolicyError> {
        let policy = policy.normalized()?;
        let encrypted = self.extension_token_update(token, clear);
        exec!(
            &self.db,
            "INSERT INTO browser_runtime_settings(id,external_enabled,external_mcp_url,call_timeout_seconds,auto_disconnect_enabled,idle_timeout_seconds,profile_dir_name,encrypted_extension_token) VALUES(1,$1,$2,$3,$4,$5,$6,COALESCE($7,'')) ON CONFLICT(id) DO UPDATE SET external_enabled=excluded.external_enabled,external_mcp_url=excluded.external_mcp_url,call_timeout_seconds=excluded.call_timeout_seconds,auto_disconnect_enabled=excluded.auto_disconnect_enabled,idle_timeout_seconds=excluded.idle_timeout_seconds,profile_dir_name=excluded.profile_dir_name,encrypted_extension_token=COALESCE($7,browser_runtime_settings.encrypted_extension_token)",
            policy.external_enabled,
            &policy.external_mcp_url,
            policy.call_timeout_seconds,
            policy.auto_disconnect_enabled,
            policy.idle_timeout_seconds,
            &policy.profile_dir_name,
            encrypted.as_deref()
        )?;
        self.browser().await
    }
}
