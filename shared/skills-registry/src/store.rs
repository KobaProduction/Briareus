//! One current GitHub content row per source, with atomic generation-checked replacement.
//! No revision history, drafts, editor, publication or delegated mutation state.
use super::*;
use crate::database::Database;
use crate::sync_observer::{SyncObservation, SyncObserver, SyncPhase, SyncResult, SyncTrigger};
use std::{sync::Arc, time::Instant};
use tokio::sync::{Mutex, Semaphore};

const MAX_SOURCES: i64 = 32;
const MAX_METADATA: usize = 512 * 1024;
const MAX_SNAPSHOT_JSON: usize = 24 * 1024 * 1024;
type SourceRow = (String, i64, String, String, String);
const SELECT: &str = "SELECT id,generation,active_revision,metadata_json,snapshot_json FROM skill_sources WHERE id=$1";
const ALL: &str = "SELECT id,generation,active_revision,metadata_json,snapshot_json FROM skill_sources ORDER BY id LIMIT 33";
const UPDATE: &str = "UPDATE skill_sources SET generation=$1,active_revision=$2,metadata_json=$3,snapshot_json=$4 WHERE id=$5 AND generation=$6";

fn storage(_: sqlx::Error) -> SkillError {
    SkillError::Storage
}
fn sync_error_category(error: &SkillError) -> &'static str {
    match error {
        SkillError::Unavailable => "unavailable",
        SkillError::Storage => "storage",
        SkillError::Conflict => "conflict",
        SkillError::Disabled => "disabled",
        SkillError::InvalidSource => "invalid_source",
        SkillError::Manifest | SkillError::Metadata => "invalid_content",
        SkillError::Integrity => "integrity",
        SkillError::Limit | SkillError::Range => "limit",
        SkillError::NotFound => "not_found",
        SkillError::Denied => "denied",
    }
}
fn check_id(value: &str) -> Result<()> {
    if slug(value) {
        Ok(())
    } else {
        Err(SkillError::InvalidSource)
    }
}
fn meta(row: &SourceRow) -> Result<SourceInfo> {
    if row.3.len() > MAX_METADATA || row.1 < 0 {
        return Err(SkillError::Integrity);
    }
    let info: SourceInfo = serde_json::from_str(&row.3).map_err(|_| SkillError::Integrity)?;
    if info.source.id != row.0
        || info.generation != row.1 as u64
        || info.active.as_deref().unwrap_or("") != row.2
    {
        return Err(SkillError::Integrity);
    }
    info.source.validate()?;
    if info.source.kind != SourceKind::Github {
        return Err(SkillError::Integrity);
    }
    Ok(info)
}
fn decode(row: SourceRow) -> Result<SourceState> {
    let info = meta(&row)?;
    if row.4.len() > MAX_SNAPSHOT_JSON {
        return Err(SkillError::Integrity);
    }
    let snapshot = if row.4.is_empty() {
        None
    } else {
        Some(serde_json::from_str(&row.4).map_err(|_| SkillError::Integrity)?)
    };
    SourceState::restore(info, snapshot)
}
fn json(state: &SourceState) -> Result<(String, String)> {
    let metadata = serde_json::to_string(&state.info()).map_err(|_| SkillError::Integrity)?;
    let content = match state.snapshot() {
        Some(snapshot) => serde_json::to_string(snapshot).map_err(|_| SkillError::Integrity)?,
        None => String::new(),
    };
    if metadata.len() > MAX_METADATA || content.len() > MAX_SNAPSHOT_JSON {
        return Err(SkillError::Limit);
    }
    Ok((metadata, content))
}

#[derive(Clone)]
pub struct SkillStore {
    pub(crate) db: Database,
    pub(crate) writes: Arc<Mutex<()>>,
    imports: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    observer: Option<Arc<dyn SyncObserver>>,
}

type OldSourceRow = (String, i64, String, String);

/// Preserve one canonical active GitHub archive. Old local/editor snapshots
/// are intentionally excluded from the new current-only source schema.
fn normalize_old_source(row: &OldSourceRow) -> Result<Option<SourceInfo>> {
    let raw: serde_json::Value = serde_json::from_str(&row.3).map_err(|_| SkillError::Integrity)?;
    if raw["source"]["kind"] != "github" {
        return Ok(None);
    }
    let source: SourceSpec =
        serde_json::from_value(raw["source"].clone()).map_err(|_| SkillError::Integrity)?;
    let settings: Settings =
        serde_json::from_value(raw["settings"].clone()).map_err(|_| SkillError::Integrity)?;
    let generation = u64::try_from(row.1).map_err(|_| SkillError::Integrity)?;
    Ok(Some(SourceInfo {
        source,
        generation,
        active: None,
        settings,
        commit: None,
    }))
}

async fn read_old_active(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    info: &mut SourceInfo,
    digest: &str,
) -> Result<String> {
    if digest.is_empty() {
        return Ok(String::new());
    }
    let key = format!("{}:{}", info.source.id, digest);
    let previous: Option<String> =
        sqlx::query_scalar("SELECT snapshot_json FROM skill_revisions WHERE id=$1")
            .bind(key)
            .fetch_optional(&mut **tx)
            .await
            .map_err(storage)?;
    let Some(raw_snapshot) = previous else {
        return Ok(String::new());
    };
    let mut raw: serde_json::Value =
        serde_json::from_str(&raw_snapshot).map_err(|_| SkillError::Integrity)?;
    if !raw["parent_revision"].is_null() {
        return Ok(String::new());
    }
    raw.as_object_mut()
        .ok_or(SkillError::Integrity)?
        .remove("parent_revision");
    let snapshot: Snapshot = serde_json::from_value(raw).map_err(|_| SkillError::Integrity)?;
    if snapshot.source != info.source {
        return Ok(String::new());
    }
    snapshot.validate()?;
    info.active = Some(snapshot.digest()?);
    info.commit = snapshot.commit.clone();
    info.settings.reconcile(&snapshot);
    serde_json::to_string(&snapshot).map_err(|_| SkillError::Integrity)
}

async fn migrate_one_source(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: OldSourceRow,
) -> Result<()> {
    let Some(mut info) = normalize_old_source(&row)? else {
        sqlx::query("DELETE FROM skill_sources WHERE id=$1")
            .bind(row.0)
            .execute(&mut **tx)
            .await
            .map_err(storage)?;
        return Ok(());
    };
    let content = read_old_active(tx, &mut info, &row.2).await?;
    if info.active.is_none() {
        info.settings = Settings::default();
    }
    let metadata = serde_json::to_string(&info).map_err(|_| SkillError::Integrity)?;
    sqlx::query(
        "UPDATE skill_sources SET active_revision=$1,metadata_json=$2,snapshot_json=$3 WHERE id=$4",
    )
    .bind(info.active.unwrap_or_default())
    .bind(metadata)
    .bind(content)
    .bind(&row.0)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(())
}

async fn upgrade_v1_to_current(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> Result<()> {
    sqlx::query("ALTER TABLE skill_sources ADD COLUMN snapshot_json TEXT NOT NULL DEFAULT ''")
        .execute(&mut **tx)
        .await
        .map_err(storage)?;
    let rows=sqlx::query_as::<_,OldSourceRow>(
        "SELECT id,generation,active_revision,metadata_json FROM skill_sources ORDER BY id LIMIT 33")
        .fetch_all(&mut **tx).await.map_err(storage)?;
    if rows.len() > MAX_SOURCES as usize {
        return Err(SkillError::Limit);
    }
    for row in rows {
        migrate_one_source(tx, row).await?;
    }
    sqlx::query("DROP TABLE IF EXISTS skill_delegation")
        .execute(&mut **tx)
        .await
        .map_err(storage)?;
    sqlx::query("DROP TABLE skill_revisions")
        .execute(&mut **tx)
        .await
        .map_err(storage)?;
    sqlx::query("UPDATE skills_manager_schema SET version='0002_current'")
        .execute(&mut **tx)
        .await
        .map_err(storage)?;
    Ok(())
}

impl SkillStore {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            writes: Arc::new(Mutex::new(())),
            imports: Arc::new(Semaphore::new(1)),
            reads: Arc::new(Semaphore::new(4)),
            observer: None,
        }
    }

    pub async fn prepare_postgres(db: &Database) -> Result<()> {
        let Database::Postgres(pool) = db else {
            return Err(SkillError::InvalidSource);
        };
        let mut tx = pool.begin().await.map_err(storage)?;
        let search_path: String = sqlx::query_scalar("SHOW search_path")
            .fetch_one(&mut *tx)
            .await
            .map_err(storage)?;
        if search_path != "skills_manager" {
            return Err(SkillError::InvalidSource);
        }
        sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736001)")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        let exists: bool =
            sqlx::query_scalar("SELECT to_regnamespace('skills_manager') IS NOT NULL")
                .fetch_one(&mut *tx)
                .await
                .map_err(storage)?;
        if !exists {
            sqlx::raw_sql("CREATE SCHEMA skills_manager; SET LOCAL search_path TO skills_manager")
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
            sqlx::raw_sql(include_str!("schema.sql"))
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        } else {
            let version: String = sqlx::query_scalar("SELECT version FROM skills_manager_schema")
                .fetch_one(&mut *tx)
                .await
                .map_err(storage)?;
            match version.as_str() {
                "0002_current" => {}
                "0001_registry" => upgrade_v1_to_current(&mut tx).await?,
                _ => return Err(SkillError::Integrity),
            }
        }
        tx.commit().await.map_err(storage)?;
        db.require_ready().await.map_err(|_| SkillError::Integrity)
    }

    pub async fn create(&self, source: SourceSpec) -> Result<SourceInfo> {
        let _lock = self.writes.lock().await;
        let state = SourceState::new(source)?;
        let info = state.info();
        let (metadata, content) = json(&state)?;
        let sql = "INSERT INTO skill_sources (id,generation,active_revision,metadata_json,snapshot_json) VALUES ($1,0,'',$2,$3) ON CONFLICT(id) DO NOTHING";
        macro_rules! create {
            ($pool:expr) => {{
                let mut tx = $pool.begin().await.map_err(storage)?;
                let count: i64 = sqlx::query_scalar("SELECT count(*) FROM skill_sources")
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(storage)?;
                if count >= MAX_SOURCES {
                    return Err(SkillError::Limit);
                }
                let n = sqlx::query(sql)
                    .bind(&info.source.id)
                    .bind(&metadata)
                    .bind(&content)
                    .execute(&mut *tx)
                    .await
                    .map_err(storage)?
                    .rows_affected();
                if n != 1 {
                    return Err(SkillError::Conflict);
                }
                tx.commit().await.map_err(storage)?;
            }};
        }
        match &self.db {
            Database::Postgres(pool) => create!(pool),
            Database::Sqlite(pool) => create!(pool),
        }
        Ok(info)
    }

    async fn stored(&self, id: &str) -> Result<SourceState> {
        check_id(id)?;
        macro_rules! row {
            ($pool:expr) => {
                sqlx::query_as::<_, SourceRow>(SELECT)
                    .bind(id)
                    .fetch_optional($pool)
                    .await
                    .map_err(storage)?
            };
        }
        let row = match &self.db {
            Database::Postgres(pool) => row!(pool),
            Database::Sqlite(pool) => row!(pool),
        };
        decode(row.ok_or(SkillError::NotFound)?)
    }
    pub async fn info(&self, id: &str) -> Result<SourceInfo> {
        Ok(self.stored(id).await?.info())
    }
    pub async fn sources(&self) -> Result<Vec<SourceInfo>> {
        macro_rules! all {
            ($pool:expr) => {
                sqlx::query_as::<_, SourceRow>(ALL)
                    .fetch_all($pool)
                    .await
                    .map_err(storage)?
            };
        }
        let rows = match &self.db {
            Database::Postgres(pool) => all!(pool),
            Database::Sqlite(pool) => all!(pool),
        };
        if rows.len() > MAX_SOURCES as usize {
            return Err(SkillError::Limit);
        }
        rows.into_iter()
            .map(|row| Ok(decode(row)?.info()))
            .collect()
    }

    async fn save(&self, id: &str, expected: u64, state: &SourceState) -> Result<()> {
        let info = state.info();
        let (metadata, content) = json(state)?;
        macro_rules! update {
            ($pool:expr) => {
                sqlx::query(UPDATE)
                    .bind(info.generation as i64)
                    .bind(info.active.as_deref().unwrap_or(""))
                    .bind(&metadata)
                    .bind(&content)
                    .bind(id)
                    .bind(expected as i64)
                    .execute($pool)
                    .await
                    .map_err(storage)?
                    .rows_affected()
            };
        }
        let n = match &self.db {
            Database::Postgres(pool) => update!(pool),
            Database::Sqlite(pool) => update!(pool),
        };
        if n != 1 {
            return Err(SkillError::Conflict);
        }
        Ok(())
    }
    pub async fn configure(
        &self,
        id: &str,
        expected: u64,
        settings: Settings,
    ) -> Result<SourceInfo> {
        let _lock = self.writes.lock().await;
        let mut state = self.stored(id).await?;
        state.configure(expected, settings)?;
        self.save(id, expected, &state).await?;
        Ok(state.info())
    }

    /// The caller imports a validated, exact GitHub archive. This is a private
    /// owner operation; no public MCP or management route accepts raw snapshots.
    pub async fn replace_content(
        &self,
        id: &str,
        expected: u64,
        snapshot: Snapshot,
    ) -> Result<SourceInfo> {
        let _lock = self.writes.lock().await;
        let mut state = self.stored(id).await?;
        if !state.replace(expected, snapshot)? {
            return Ok(state.info());
        }
        self.save(id, expected, &state).await?;
        Ok(state.info())
    }
    /// Install an owner-local observer without altering registry semantics.
    pub fn with_sync_observer(mut self, observer: Arc<dyn SyncObserver>) -> Self {
        self.observer = Some(observer);
        self
    }
    pub async fn import_github(&self, id: &str, expected: u64) -> Result<SourceInfo> {
        self.observed_sync(id, expected, SyncTrigger::Import, None)
            .await
    }
    pub async fn sync_github(&self, id: &str, expected: u64) -> Result<SourceInfo> {
        self.observed_sync(id, expected, SyncTrigger::Manual, None)
            .await
    }
    pub async fn sync_github_branch(
        &self,
        id: &str,
        expected: u64,
        branch: &str,
    ) -> Result<SourceInfo> {
        self.observed_sync(id, expected, SyncTrigger::Webhook, Some(branch))
            .await
    }
    pub async fn sync_github_polling(&self, id: &str, expected: u64) -> Result<SourceInfo> {
        self.observed_sync(id, expected, SyncTrigger::Poll, None)
            .await
    }
    async fn observed_sync(
        &self,
        id: &str,
        expected: u64,
        trigger: SyncTrigger,
        branch: Option<&str>,
    ) -> Result<SourceInfo> {
        let started = Instant::now();
        let mut phase = SyncPhase::Admission;
        let mut previous = None;
        let result = self
            .perform_sync(id, expected, trigger, branch, &mut phase, &mut previous)
            .await;
        if let Some(observer) = &self.observer {
            let (outcome, error_category) = match &result {
                Ok(info) if info.active != previous => (SyncResult::Updated, "none"),
                Ok(_) => (SyncResult::Unchanged, "none"),
                Err(error) => (SyncResult::Failed, sync_error_category(error)),
            };
            observer.observe(SyncObservation {
                source: if slug(id) { id } else { "invalid" },
                trigger,
                result: outcome,
                phase,
                error_category,
                elapsed: started.elapsed(),
            });
        }
        result
    }
    async fn perform_sync(
        &self,
        id: &str,
        expected: u64,
        trigger: SyncTrigger,
        branch: Option<&str>,
        phase: &mut SyncPhase,
        previous: &mut Option<String>,
    ) -> Result<SourceInfo> {
        let _slot = self
            .imports
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        let info = self.info(id).await?;
        if info.generation != expected {
            return Err(SkillError::Conflict);
        }
        let importing = trigger == SyncTrigger::Import;
        if importing && info.active.is_some() {
            return Err(SkillError::InvalidSource);
        }
        if !importing && (!info.settings.enabled || info.active.is_none()) {
            return Err(SkillError::Disabled);
        }
        *previous = info.active.clone();
        *phase = SyncPhase::Configuration;
        let branch = match branch {
            Some(branch) if super::webhook_config::valid_branch(branch) => Some(branch.to_owned()),
            Some(_) => return Err(SkillError::InvalidSource),
            None => self.configured_branch(id).await?,
        };
        self.fetch_and_replace(id, expected, &info, branch.as_deref(), phase)
            .await
    }
    async fn fetch_and_replace(
        &self,
        id: &str,
        expected: u64,
        info: &SourceInfo,
        branch: Option<&str>,
        phase: &mut SyncPhase,
    ) -> Result<SourceInfo> {
        *phase = SyncPhase::FetchHead;
        let commit = match branch {
            Some(branch) => super::import::fetch_github_head_ref(&info.source, branch).await?,
            None => super::import::fetch_github_head(&info.source).await?,
        };
        if info.commit.as_deref() == Some(&commit) {
            if self.info(id).await?.generation != expected {
                return Err(SkillError::Conflict);
            }
            return Ok(info.clone());
        }
        *phase = SyncPhase::FetchArchive;
        let snapshot = fetch_github_archive(info.source.clone(), commit).await?;
        *phase = SyncPhase::Persist;
        self.replace_content(id, expected, snapshot).await
    }

    pub async fn bootstrap(&self, id: &str, service: Option<&str>) -> Result<Bootstrap> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.stored(id).await?.bootstrap(service)
    }
    pub async fn list_files(
        &self,
        id: &str,
        digest: &str,
        key: &SkillKey,
    ) -> Result<Vec<FileInfo>> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.stored(id).await?.list_files(digest, key)
    }
    pub async fn read(
        &self,
        id: &str,
        digest: &str,
        key: &SkillKey,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ReadChunk> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.stored(id)
            .await?
            .read(digest, key, path, offset, limit)
    }
    pub async fn review(&self, id: &str, digest: &str) -> Result<Vec<SkillSummary>> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.stored(id).await?.review(digest)
    }
    pub async fn review_files(
        &self,
        id: &str,
        digest: &str,
        key: &SkillKey,
    ) -> Result<Vec<FileInfo>> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.stored(id).await?.review_files(digest, key)
    }
    pub async fn review_read(
        &self,
        id: &str,
        digest: &str,
        key: &SkillKey,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ReadChunk> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.stored(id)
            .await?
            .review_read(digest, key, path, offset, limit)
    }
}
