//! SQLx repository: atomic compare-and-swap metadata and immutable revision rows.
//! MCP reads load only the active revision; management can inspect candidates.
use super::*;
use crate::database::Database;
use crate::delegation::{self, Authorization};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{Mutex, Semaphore};

const MAX_SOURCES: i64 = 32;
const MAX_METADATA: usize = 512 * 1024;
const MAX_SNAPSHOT_JSON: usize = 24 * 1024 * 1024;
type MetaRow = (i64, String, String);
type ActiveRow = (i64, String, String, Option<String>);

#[derive(Clone)]
pub struct SkillStore {
    pub(crate) db: Database,
    pub(crate) writes: Arc<Mutex<()>>,
    imports: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    exports: Arc<Semaphore>,
}
fn storage(_: sqlx::Error) -> SkillError {
    SkillError::Storage
}
fn id(value: &str) -> Result<&str> {
    if slug(value) {
        Ok(value)
    } else {
        Err(SkillError::InvalidSource)
    }
}
fn digest_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn metadata(row: MetaRow, source: &str) -> Result<SourceInfo> {
    let (generation, active, json) = row;
    if json.len() > MAX_METADATA {
        return Err(SkillError::Integrity);
    }
    let info: SourceInfo = serde_json::from_str(&json).map_err(|_| SkillError::Integrity)?;
    if info.source.id != source
        || i64::try_from(info.generation).ok() != Some(generation)
        || info.active.as_deref().unwrap_or("") != active
        || info.revisions.len() > 4
        || info.revisions.iter().any(|r| !digest_key(&r.digest))
    {
        return Err(SkillError::Integrity);
    }
    info.source.validate()?;
    Ok(info)
}
fn serialize_meta(info: &SourceInfo) -> Result<String> {
    let json = serde_json::to_string(info).map_err(|_| SkillError::Integrity)?;
    if json.len() > MAX_METADATA {
        return Err(SkillError::Limit);
    }
    Ok(json)
}
fn serialize_snapshot(snapshot: &Snapshot) -> Result<String> {
    let json = serde_json::to_string(snapshot).map_err(|_| SkillError::Integrity)?;
    if json.len() > MAX_SNAPSHOT_JSON {
        return Err(SkillError::Limit);
    }
    Ok(json)
}
fn parse_snapshot(json: &str) -> Result<Snapshot> {
    if json.len() > MAX_SNAPSHOT_JSON {
        return Err(SkillError::Integrity);
    }
    serde_json::from_str(json).map_err(|_| SkillError::Integrity)
}
fn generation(info: &SourceInfo) -> Result<i64> {
    i64::try_from(info.generation).map_err(|_| SkillError::Limit)
}
const META: &str = "SELECT generation,active_revision,metadata_json FROM skill_sources WHERE id=$1";
const ACTIVE: &str = "SELECT s.generation,s.active_revision,s.metadata_json,r.snapshot_json FROM skill_sources s LEFT JOIN skill_revisions r ON r.id=(s.id || ':' || s.active_revision) WHERE s.id=$1";
const SNAPSHOT: &str = "SELECT snapshot_json FROM skill_revisions WHERE id=$1";
const UPDATE: &str = "UPDATE skill_sources SET generation=$1,active_revision=$2,metadata_json=$3 WHERE id=$4 AND generation=$5";
enum Change {
    Stage(Snapshot),
    Install(Snapshot),
    Sync {
        snapshot: Snapshot,
        operator: Option<String>,
    },
    Draft {
        parent: Option<String>,
        edit: DraftEdit,
    },
    DraftBatch {
        parent: Option<String>,
        edits: Vec<DraftEdit>,
    },
    Patch(DelegatedAction),
    Activate(String),
    Configure(Settings),
    RemoveRevision(String),
    RemoveSource,
}
type MigrationRow = (String, String, String, String);
fn revision_insert(
    source: &str,
    state: &SourceState,
    digest: &str,
) -> Result<(String, String, String)> {
    Ok((
        format!("{source}:{digest}"),
        digest.to_owned(),
        serialize_snapshot(state.snapshot(digest)?)?,
    ))
}

fn sync_snapshot(
    state: &mut SourceState,
    before: &SourceInfo,
    expected: u64,
    snapshot: Snapshot,
) -> Result<Option<(String, Vec<String>)>> {
    let previous_active = before.active.clone();
    let revision = state.sync_upstream(expected, snapshot)?;
    if revision.is_none() || state.info().active == previous_active {
        return Ok(None);
    }
    let digest = revision.ok_or(SkillError::Integrity)?;
    let updated = state.info();
    let retired = before
        .revisions
        .iter()
        .filter(|old| !updated.revisions.iter().any(|now| now.digest == old.digest))
        .map(|old| old.digest.clone())
        .collect();
    Ok(Some((digest, retired)))
}

fn install_snapshot(
    state: &mut SourceState,
    expected: u64,
    snapshot: Snapshot,
) -> Result<Option<String>> {
    let before = state.info();
    if before.source.kind != SourceKind::Github
        || before.active.is_some()
        || snapshot.parent_revision.is_some()
        || snapshot.commit.is_none()
    {
        return Err(SkillError::InvalidSource);
    }
    let digest = state.stage(expected, snapshot)?;
    let new_revision = (state.info().generation != expected).then(|| digest.clone());
    state.activate(state.info().generation, &digest)?;
    let mut settings = state.info().settings;
    settings.enabled = true;
    state.configure(state.info().generation, settings)?;
    Ok(new_revision)
}

fn validate_transfer(id: &str, info: SourceInfo, rows: &[MigrationRow]) -> Result<()> {
    let mut snapshots = BTreeMap::new();
    for (key, source, digest, body) in rows {
        if source != id || !digest_key(digest) || key != &format!("{id}:{digest}") {
            return Err(SkillError::Integrity);
        }
        let snapshot = parse_snapshot(body)?;
        if snapshot.source != info.source || snapshot.digest()? != *digest {
            return Err(SkillError::Integrity);
        }
        for package in snapshot.packages.values() {
            for skill in package.skills.values() {
                for (path, blob) in &skill.files {
                    relative_path(path)?;
                    blob.verified_bytes()?;
                }
            }
        }
        if snapshots.insert(digest.clone(), snapshot).is_some() {
            return Err(SkillError::Integrity);
        }
    }
    SourceState::restore(info, snapshots, false)?;
    Ok(())
}
// UPDATE obtains the row write lock in both backends. It serializes grant
// revocation and delegated commits, including across owner instances.
macro_rules! policy_lock {
    ($tx:expr) => {{
        let n = sqlx::query("UPDATE skill_delegation SET version=version WHERE id=1 AND version=1")
            .execute(&mut *$tx)
            .await
            .map_err(storage)?
            .rows_affected();
        if n != 1 {
            return Err(SkillError::Integrity);
        }
        let raw: String =
            sqlx::query_scalar("SELECT state_json FROM skill_delegation WHERE id=1 AND version=1")
                .fetch_one(&mut *$tx)
                .await
                .map_err(storage)?;
        delegation::decode(&raw)?
    }};
}
macro_rules! policy_save {
    ($tx:expr, $state:expr) => {{
        let raw = delegation::encode(&$state)?;
        let n = sqlx::query("UPDATE skill_delegation SET state_json=$1 WHERE id=1 AND version=1")
            .bind(raw)
            .execute(&mut *$tx)
            .await
            .map_err(storage)?
            .rows_affected();
        if n != 1 {
            return Err(SkillError::Integrity);
        }
    }};
}
macro_rules! commit_guard {
    ($tx:expr, $auth:expr) => {
        if let Some(auth) = $auth {
            let mut state = policy_lock!($tx);
            auth.record(&mut state)?;
            policy_save!($tx, state);
        }
    };
}

impl SkillStore {
    pub async fn delegation_state(&self) -> Result<DelegationState> {
        let q = "SELECT state_json FROM skill_delegation WHERE id=1 AND version=1";
        let raw: String = match &self.db {
            Database::Postgres(p) => sqlx::query_scalar(q).fetch_one(p).await,
            Database::Sqlite(p) => sqlx::query_scalar(q).fetch_one(p).await,
        }
        .map_err(storage)?;
        delegation::decode(&raw)
    }
    pub async fn observe_client(&self, actor: &VerifiedSkillClient) -> Result<ClientAccess> {
        macro_rules! observe {
            ($p:expr) => {{
                let mut tx = $p.begin().await.map_err(storage)?;
                let mut state = policy_lock!(tx);
                let row = delegation::observe(&mut state, actor)?;
                policy_save!(tx, state);
                tx.commit().await.map_err(storage)?;
                Ok(row)
            }};
        }
        match &self.db {
            Database::Postgres(p) => observe!(p),
            Database::Sqlite(p) => observe!(p),
        }
    }
    pub async fn update_grants(
        &self,
        operator: &str,
        client: &str,
        request: GrantUpdate,
    ) -> Result<DelegationState> {
        macro_rules! update {
            ($p:expr) => {{
                let mut tx = $p.begin().await.map_err(storage)?;
                let mut state = policy_lock!(tx);
                delegation::update(&mut state, operator, client, request)?;
                policy_save!(tx, state);
                tx.commit().await.map_err(storage)?;
                Ok(state)
            }};
        }
        match &self.db {
            Database::Postgres(p) => update!(p),
            Database::Sqlite(p) => update!(p),
        }
    }
    pub async fn require_grant(
        &self,
        actor: &VerifiedSkillClient,
        permission: SkillPermission,
        scope: GrantScope,
    ) -> Result<()> {
        delegation::allowed(
            &self.delegation_state().await?,
            actor,
            &[SkillGrant { permission, scope }],
        )
    }
    pub async fn delegated_mutation(
        &self,
        actor: VerifiedSkillClient,
        request: DelegatedMutation,
    ) -> Result<SourceInfo> {
        let required = request.required()?;
        let auth = Authorization {
            actor,
            required,
            operation: request.operation(),
        };
        delegation::allowed(&self.delegation_state().await?, &auth.actor, &auth.required)?;
        let source = &request.source;
        let expected = request.generation;
        let change = match request.action {
            DelegatedAction::CreateSource { spec } => {
                return self.create_authorized(spec, Some(&auth)).await;
            }
            DelegatedAction::Import { commit } => {
                let _slot = self
                    .imports
                    .try_acquire()
                    .map_err(|_| SkillError::Unavailable)?;
                let info = self.info(source).await?;
                if info.generation != expected {
                    return Err(SkillError::Conflict);
                }
                let snapshot = fetch_github_archive(info.source, commit).await?;
                return self
                    .edit_authorized(source, expected, Change::Stage(snapshot), Some(auth))
                    .await;
            }
            DelegatedAction::Draft { parent, edits } => Change::DraftBatch { parent, edits },
            DelegatedAction::Activate { revision } => Change::Activate(revision),
            DelegatedAction::RemoveRevision { revision } => Change::RemoveRevision(revision),
            DelegatedAction::RemoveSource => Change::RemoveSource,
            patch => Change::Patch(patch),
        };
        self.edit_authorized(source, expected, change, Some(auth))
            .await
    }

    /// Synchronize exactly the operator-configured GitHub HEAD in one
    /// transaction. The caller cannot choose a remote URL or commit.
    /// A signed client is limited to this update permission, separately
    /// revocable from all administrative grants.
    pub async fn sync_github(
        &self,
        source: &str,
        expected: u64,
        actor: Option<VerifiedSkillClient>,
        operator: Option<String>,
    ) -> Result<SourceInfo> {
        if actor.is_some() == operator.is_some() {
            return Err(SkillError::Denied);
        }
        let branch = self.configured_branch(source).await?;
        self.sync_github_with_reference(source, expected, actor, operator, branch.as_deref())
            .await
    }

    /// Refresh the branch explicitly configured for this signed library webhook.
    /* Internal reconciliation is not an operator action and creates no audit event. */
    pub async fn sync_github_polling(&self, source: &str, expected: u64) -> Result<SourceInfo> {
        let branch = self.configured_branch(source).await?;
        self.sync_github_with_reference(source, expected, None, None, branch.as_deref())
            .await
    }

    pub async fn sync_github_branch(
        &self,
        source: &str,
        expected: u64,
        branch: &str,
        operator: String,
    ) -> Result<SourceInfo> {
        if !super::webhook_config::valid_branch(branch) {
            return Err(SkillError::InvalidSource);
        }
        self.sync_github_with_reference(source, expected, None, Some(operator), Some(branch))
            .await
    }

    async fn sync_github_with_reference(
        &self,
        source: &str,
        expected: u64,
        actor: Option<VerifiedSkillClient>,
        operator: Option<String>,
        branch: Option<&str>,
    ) -> Result<SourceInfo> {
        if actor.is_some() && operator.is_some()
            || operator.as_ref().is_some_and(|id| !valid_principal_key(id))
        {
            return Err(SkillError::Denied);
        }
        let auth = actor.map(|actor| Authorization {
            actor,
            required: vec![SkillGrant {
                permission: SkillPermission::Update,
                scope: GrantScope::source(source),
            }],
            operation: "update_source",
        });
        if let Some(auth) = &auth {
            delegation::allowed(&self.delegation_state().await?, &auth.actor, &auth.required)?;
        }
        let _slot = self
            .imports
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        let before = self.info(source).await?;
        if before.generation != expected {
            return Err(SkillError::Conflict);
        }
        if before.source.kind != SourceKind::Github
            || !before.settings.enabled
            || before.active.is_none()
        {
            return Err(SkillError::Disabled);
        }
        let current = before
            .revisions
            .iter()
            .find(|r| Some(&r.digest) == before.active.as_ref())
            .ok_or(SkillError::Integrity)?;
        if !current.approved {
            return Err(SkillError::Conflict);
        }

        let commit = match branch {
            Some(reference) => {
                super::import::fetch_github_head_ref(&before.source, reference).await?
            }
            None => super::import::fetch_github_head(&before.source).await?,
        };
        if current.commit.as_deref() == Some(commit.as_str())
            && current.parent_revision.is_none()
            && before.revisions.len() == 1
            && before.settings.public_skills.is_empty()
            && before.settings.mandatory.is_empty()
        {
            // No source mutation, but still reject a revoked client or a
            // stale generation after the potentially slow remote request.
            if self.info(source).await?.generation != expected {
                return Err(SkillError::Conflict);
            }
            if let Some(auth) = &auth {
                delegation::allowed(&self.delegation_state().await?, &auth.actor, &auth.required)?;
            }
            return Ok(before);
        }
        let snapshot = fetch_github_archive(before.source, commit).await?;
        self.edit_authorized(source, expected, Change::Sync { snapshot, operator }, auth)
            .await
    }

    #[cfg(test)]
    pub(crate) async fn sync_fixture(
        &self,
        source: &str,
        generation: u64,
        snapshot: Snapshot,
        actor: VerifiedSkillClient,
    ) -> Result<SourceInfo> {
        let auth = Authorization {
            actor,
            required: vec![SkillGrant {
                permission: SkillPermission::Update,
                scope: GrantScope::source(source),
            }],
            operation: "update_source",
        };
        delegation::allowed(&self.delegation_state().await?, &auth.actor, &auth.required)?;
        self.edit_authorized(
            source,
            generation,
            Change::Sync {
                snapshot,
                operator: None,
            },
            Some(auth),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn sync_fixture_operator(
        &self,
        source: &str,
        generation: u64,
        snapshot: Snapshot,
        operator: &str,
    ) -> Result<SourceInfo> {
        if !valid_principal_key(operator) {
            return Err(SkillError::Denied);
        }
        self.edit_authorized(
            source,
            generation,
            Change::Sync {
                snapshot,
                operator: Some(operator.to_owned()),
            },
            None,
        )
        .await
    }

    /// PostgreSQL uses the existing node database and credential, with a
    /// fixed owner search_path. Startup initializes or transfers atomically.
    /// Once the owner schema exists, no legacy table is read by this method.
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
        if exists {
            tx.commit().await.map_err(storage)?;
            db.require_ready()
                .await
                .map_err(|_| SkillError::Integrity)?;
            return Ok(());
        }
        let (sources_exist, revisions_exist): (bool,bool) = sqlx::query_as(
            "SELECT to_regclass('public.skill_sources') IS NOT NULL, to_regclass('public.skill_revisions') IS NOT NULL"
        ).fetch_one(&mut *tx).await.map_err(storage)?;
        if sources_exist != revisions_exist {
            return Err(SkillError::Integrity);
        }
        if sources_exist {
            // Serialize with the previous registry writer. Old readers may
            // finish; old writes cannot race the copy or resume after it.
            sqlx::raw_sql("LOCK TABLE public.skill_sources, public.skill_revisions IN SHARE ROW EXCLUSIVE MODE")
                .execute(&mut *tx).await.map_err(storage)?;
        }
        sqlx::raw_sql("CREATE SCHEMA skills_manager; SET LOCAL search_path TO skills_manager")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        sqlx::raw_sql(include_str!("schema.sql"))
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        if sources_exist {
            let sources = sqlx::query_as::<_, (String, i64, String, String)>(
                "SELECT id,generation,active_revision,metadata_json FROM public.skill_sources ORDER BY id LIMIT 33"
            ).fetch_all(&mut *tx).await.map_err(storage)?;
            if sources.len() > MAX_SOURCES as usize {
                return Err(SkillError::Limit);
            }
            let mut copied = 0usize;
            for (id, g, a, j) in &sources {
                let info = metadata((*g, a.clone(), j.clone()), id)?;
                let rows=sqlx::query_as::<_, MigrationRow>(
                    "SELECT id,source_id,digest,snapshot_json FROM public.skill_revisions WHERE source_id=$1 ORDER BY id LIMIT 5"
                ).bind(id).fetch_all(&mut *tx).await.map_err(storage)?;
                if rows.len() != info.revisions.len() {
                    return Err(SkillError::Integrity);
                }
                validate_transfer(id, info, &rows)?;
                sqlx::query("INSERT INTO skill_sources(id,generation,active_revision,metadata_json) VALUES($1,$2,$3,$4)")
                    .bind(id).bind(g).bind(a).bind(j).execute(&mut *tx).await.map_err(storage)?;
                for (key, source, digest, body) in &rows {
                    sqlx::query("INSERT INTO skill_revisions(id,source_id,digest,snapshot_json) VALUES($1,$2,$3,$4)")
                        .bind(key).bind(source).bind(digest).bind(body).execute(&mut *tx).await.map_err(storage)?;
                    copied += 1;
                }
            }
            let expected: i64 = sqlx::query_scalar("SELECT count(*) FROM public.skill_revisions")
                .fetch_one(&mut *tx)
                .await
                .map_err(storage)?;
            if expected != copied as i64 {
                return Err(SkillError::Integrity);
            }
            sqlx::raw_sql(include_str!("legacy-fence.sql"))
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        tx.commit().await.map_err(storage)?;
        db.require_ready()
            .await
            .map_err(|_| SkillError::Integrity)?;
        Ok(())
    }

    /// One-time transfer from the legacy Control Panel registry. The operator
    /// must quiesce legacy writers before starting this operation. The source
    /// is never modified; the destination is committed only after all
    /// metadata, revisions and file bytes have passed integrity validation.
    /// Explicit local SQLite transfer; PostgreSQL uses prepare_postgres.
    pub async fn copy_legacy(legacy: &Database, destination: &Database) -> Result<(usize, usize)> {
        macro_rules! copy { ($src:expr, $dst:expr, $readonly:expr, $empty:expr) => {{
            let mut from = $src.begin().await.map_err(storage)?;
            if let Some(command) = $readonly {
                sqlx::raw_sql(command).execute(&mut *from).await.map_err(storage)?;
            }
            let mut to = $dst.begin().await.map_err(storage)?;
            let tables: i64 = sqlx::query_scalar($empty).fetch_one(&mut *to).await.map_err(storage)?;
            if tables != 0 { return Err(SkillError::Conflict); }
            sqlx::raw_sql(include_str!("schema.sql")).execute(&mut *to).await.map_err(storage)?;
            let sources = sqlx::query_as::<_, (String, i64, String, String)>(
                "SELECT id,generation,active_revision,metadata_json FROM skill_sources ORDER BY id LIMIT 33"
            ).fetch_all(&mut *from).await.map_err(storage)?;
            if sources.len() > MAX_SOURCES as usize { return Err(SkillError::Limit); }
            if sources.is_empty() { return Err(SkillError::NotFound); }
            let mut copied = 0usize;
            for (id, g, a, j) in &sources {
                let info = metadata((*g,a.clone(),j.clone()),id)?;
                let rows = sqlx::query_as::<_, (String,String,String,String)>(
                    "SELECT id,source_id,digest,snapshot_json FROM skill_revisions WHERE source_id=$1 ORDER BY id LIMIT 5"
                ).bind(id).fetch_all(&mut *from).await.map_err(storage)?;
                if rows.len() != info.revisions.len() { return Err(SkillError::Integrity); }
                validate_transfer(id, info, &rows)?;
                sqlx::query("INSERT INTO skill_sources(id,generation,active_revision,metadata_json) VALUES($1,$2,$3,$4)")
                    .bind(id).bind(g).bind(a).bind(j).execute(&mut *to).await.map_err(storage)?;
                for (key,source,digest,body) in &rows {
                    sqlx::query("INSERT INTO skill_revisions(id,source_id,digest,snapshot_json) VALUES($1,$2,$3,$4)")
                        .bind(key).bind(source).bind(digest).bind(body).execute(&mut *to).await.map_err(storage)?;
                    copied += 1;
                }
            }
            let expected: i64 = sqlx::query_scalar("SELECT count(*) FROM skill_revisions")
                .fetch_one(&mut *from).await.map_err(storage)?;
            if expected != copied as i64 { return Err(SkillError::Integrity); }
            from.commit().await.map_err(storage)?;
            to.commit().await.map_err(storage)?;
            Ok((sources.len(), copied))
        }}; }
        match (legacy, destination) {
            (Database::Sqlite(src), Database::Sqlite(dst)) => copy!(
                src,
                dst,
                None::<&str>,
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"
            ),
            _ => Err(SkillError::InvalidSource),
        }
    }

    pub fn new(db: Database) -> Self {
        Self {
            db,
            writes: Arc::new(Mutex::new(())),
            imports: Arc::new(Semaphore::new(1)),
            reads: Arc::new(Semaphore::new(4)),
            exports: Arc::new(Semaphore::new(1)),
        }
    }
    pub async fn create(&self, spec: SourceSpec) -> Result<SourceInfo> {
        self.create_authorized(spec, None).await
    }
    async fn create_authorized(
        &self,
        spec: SourceSpec,
        auth: Option<&Authorization>,
    ) -> Result<SourceInfo> {
        let _lock = self.writes.lock().await;
        let info = SourceState::new(spec)?.info();
        let json = serialize_meta(&info)?;
        macro_rules! create{($pool:expr)=>{{
            let mut tx=$pool.begin().await.map_err(storage)?;
            commit_guard!(tx, auth);
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM skill_sources").fetch_one(&mut *tx).await.map_err(storage)?;
            if count>=MAX_SOURCES{return Err(SkillError::Limit);}
            let rows=sqlx::query("INSERT INTO skill_sources(id,generation,active_revision,metadata_json) VALUES($1,0,'',$2) ON CONFLICT(id) DO NOTHING")
                .bind(&info.source.id).bind(&json).execute(&mut *tx).await.map_err(storage)?.rows_affected();
            if rows!=1{return Err(SkillError::Conflict);}
            tx.commit().await.map_err(storage)?;
        }}}
        match &self.db {
            Database::Postgres(p) => create!(p),
            Database::Sqlite(p) => create!(p),
        }
        Ok(info)
    }
    pub async fn sources(&self) -> Result<Vec<SourceInfo>> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        let sql = "SELECT id,generation,active_revision,metadata_json FROM skill_sources ORDER BY id LIMIT 33";
        macro_rules! list {
            ($p:expr) => {
                sqlx::query_as::<_, (String, i64, String, String)>(sql)
                    .fetch_all($p)
                    .await
                    .map_err(storage)?
            };
        }
        let rows = match &self.db {
            Database::Postgres(p) => list!(p),
            Database::Sqlite(p) => list!(p),
        };
        if rows.len() > MAX_SOURCES as usize {
            return Err(SkillError::Integrity);
        }
        rows.into_iter()
            .map(|(id, g, a, j)| metadata((g, a, j), &id))
            .collect()
    }
    pub async fn info(&self, source: &str) -> Result<SourceInfo> {
        id(source)?;
        macro_rules! meta {
            ($p:expr) => {
                sqlx::query_as::<_, MetaRow>(META)
                    .bind(source)
                    .fetch_optional($p)
                    .await
                    .map_err(storage)?
            };
        }
        metadata(
            match &self.db {
                Database::Postgres(p) => meta!(p),
                Database::Sqlite(p) => meta!(p),
            }
            .ok_or(SkillError::NotFound)?,
            source,
        )
    }
    async fn stored_snapshot(&self, source: &str, digest: &str) -> Result<Snapshot> {
        if !digest_key(digest) {
            return Err(SkillError::InvalidSource);
        }
        let key = format!("{source}:{digest}");
        macro_rules! snap {
            ($p:expr) => {
                sqlx::query_scalar::<_, String>(SNAPSHOT)
                    .bind(&key)
                    .fetch_optional($p)
                    .await
                    .map_err(storage)?
            };
        }
        let json = match &self.db {
            Database::Postgres(p) => snap!(p),
            Database::Sqlite(p) => snap!(p),
        }
        .ok_or(SkillError::NotFound)?;
        let snapshot = parse_snapshot(&json)?;
        if snapshot.source.id != source || snapshot.digest()? != digest {
            return Err(SkillError::Integrity);
        }
        Ok(snapshot)
    }
    async fn full(&self, source: &str) -> Result<SourceState> {
        let info = self.info(source).await?;
        let mut snapshots = BTreeMap::new();
        for r in &info.revisions {
            snapshots.insert(
                r.digest.clone(),
                self.stored_snapshot(source, &r.digest).await?,
            );
        }
        SourceState::restore(info, snapshots, false)
    }
    async fn active(&self, source: &str) -> Result<SourceState> {
        id(source)?;
        macro_rules! active {
            ($p:expr) => {
                sqlx::query_as::<_, ActiveRow>(ACTIVE)
                    .bind(source)
                    .fetch_optional($p)
                    .await
                    .map_err(storage)?
            };
        }
        let (g, a, j, snapshot) = match &self.db {
            Database::Postgres(p) => active!(p),
            Database::Sqlite(p) => active!(p),
        }
        .ok_or(SkillError::NotFound)?;
        let info = metadata((g, a, j), source)?;
        let mut snapshots = BTreeMap::new();
        match (info.active.as_deref(), snapshot) {
            (Some(d), Some(j)) => {
                snapshots.insert(d.to_owned(), parse_snapshot(&j)?);
            }
            (None, None) => {}
            _ => return Err(SkillError::Integrity),
        }
        SourceState::restore(info, snapshots, true)
    }
    async fn edit(&self, source: &str, expected: u64, change: Change) -> Result<SourceInfo> {
        self.edit_authorized(source, expected, change, None).await
    }
    async fn recheck_edit_authority(&self, auth: Option<&Authorization>) -> Result<()> {
        if let Some(auth) = auth {
            delegation::allowed(&self.delegation_state().await?, &auth.actor, &auth.required)?;
        }
        Ok(())
    }

    async fn edit_authorized(
        &self,
        source: &str,
        expected: u64,
        change: Change,
        mut auth: Option<Authorization>,
    ) -> Result<SourceInfo> {
        let _lock = self.writes.lock().await;
        let mut state = self.full(source).await?;
        let before = state.info();
        if before.generation != expected {
            return Err(SkillError::Conflict);
        }
        if let (Change::DraftBatch { parent, .. }, Some(auth)) = (&change, auth.as_mut()) {
            delegation::parent_requirements(source, &before, parent.as_deref(), auth);
            delegation::allowed(&self.delegation_state().await?, &auth.actor, &auth.required)?;
        }
        let mut insert = None;
        let mut remove = None;
        let mut retired = Vec::new();
        let mut operator_update: Option<String> = None;
        let remove_source = matches!(change, Change::RemoveSource);
        // Build a candidate under the same generation check as every mutation.
        let change = match change {
            Change::Draft { parent, edit } => Change::Stage(state.draft(parent.as_deref(), edit)?),
            Change::DraftBatch { parent, edits } => {
                Change::Stage(state.draft_batch(parent.as_deref(), edits)?)
            }
            Change::Patch(patch) => Change::Configure(delegation::patch_settings(&before, &patch)?),
            other => other,
        };
        match change {
            Change::Draft { .. } | Change::DraftBatch { .. } | Change::Patch(_) => unreachable!(),
            Change::Sync { snapshot, operator } => {
                operator_update = operator;
                let Some((digest, previous)) =
                    sync_snapshot(&mut state, &before, expected, snapshot)?
                else {
                    self.recheck_edit_authority(auth.as_ref()).await?;
                    return Ok(before);
                };
                retired = previous
                    .into_iter()
                    .map(|old| format!("{source}:{old}"))
                    .collect();
                if !before.revisions.iter().any(|r| r.digest == digest) {
                    insert = Some(revision_insert(source, &state, &digest)?);
                }
            }
            Change::Install(snapshot) => {
                if let Some(digest) = install_snapshot(&mut state, expected, snapshot)? {
                    insert = Some(revision_insert(source, &state, &digest)?);
                }
            }
            Change::Stage(snapshot) => {
                let digest = state.stage(expected, snapshot)?;
                if state.info().generation == expected {
                    self.recheck_edit_authority(auth.as_ref()).await?;
                    return Ok(before);
                }
                insert = Some((
                    format!("{source}:{digest}"),
                    digest.clone(),
                    serialize_snapshot(state.snapshot(&digest)?)?,
                ));
            }
            Change::Activate(digest) => state.activate(expected, &digest)?,
            Change::Configure(settings) => state.configure(expected, settings)?,
            Change::RemoveRevision(digest) => {
                state.remove_revision(expected, &digest)?;
                remove = Some(format!("{source}:{digest}"));
            }
            Change::RemoveSource => {
                if before.settings.enabled || !before.settings.mandatory.is_empty() {
                    return Err(SkillError::Policy);
                }
            }
        }
        let info = state.info();
        let json = serialize_meta(&info)?;
        let next = generation(&info)?;
        let old = generation(&before)?;
        macro_rules! edit{($p:expr)=>{{
            let mut tx=$p.begin().await.map_err(storage)?;
            commit_guard!(tx, auth.as_ref());
            if let Some(operator) = operator_update.as_deref() {
                let mut policy = policy_lock!(tx);
                delegation::event(&mut policy, operator, "update_source", GrantScope::source(source), None)?;
                policy_save!(tx, policy);
            }
            let n=if remove_source{
                sqlx::query("DELETE FROM skill_sources WHERE id=$1 AND generation=$2").bind(source).bind(old).execute(&mut *tx).await.map_err(storage)?.rows_affected()
            }else{
                sqlx::query(UPDATE).bind(next).bind(info.active.as_deref().unwrap_or("")).bind(&json).bind(source).bind(old).execute(&mut *tx).await.map_err(storage)?.rows_affected()
            };
            if n!=1{return Err(SkillError::Conflict);}
            if let Some((key,digest,snapshot))=&insert{
                sqlx::query("INSERT INTO skill_revisions(id,source_id,digest,snapshot_json) VALUES($1,$2,$3,$4)").bind(key).bind(source).bind(digest).bind(snapshot).execute(&mut *tx).await.map_err(storage)?;
            }
            if let Some(key)=&remove{
                let n=sqlx::query("DELETE FROM skill_revisions WHERE id=$1").bind(key).execute(&mut *tx).await.map_err(storage)?.rows_affected();
                if n!=1{return Err(SkillError::Integrity);}
            }
            for key in &retired {
                let n=sqlx::query("DELETE FROM skill_revisions WHERE id=$1").bind(key).execute(&mut *tx).await.map_err(storage)?.rows_affected();
                if n!=1{return Err(SkillError::Integrity);}
            }
            if remove_source{
                sqlx::query("DELETE FROM skill_revisions WHERE source_id=$1").bind(source).execute(&mut *tx).await.map_err(storage)?;
            }
            tx.commit().await.map_err(storage)?;
        }}}
        match &self.db {
            Database::Postgres(p) => edit!(p),
            Database::Sqlite(p) => edit!(p),
        }
        Ok(info)
    }
    /// Resolve HEAD only on explicit request; staging still requires an exact SHA.
    pub async fn upstream_commit(&self, source: &str, expected: u64) -> Result<UpstreamCommit> {
        let _slot = self
            .imports
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        let info = self.info(source).await?;
        if info.generation != expected {
            return Err(SkillError::Conflict);
        }
        let commit = super::import::fetch_github_head(&info.source).await?;
        if self.info(source).await?.generation != expected {
            return Err(SkillError::Conflict);
        }
        Ok(UpstreamCommit {
            generation: expected,
            commit,
        })
    }

    /// Keep a single bounded export in flight; no persistent archive or publication.
    pub async fn export(&self, source: &str, request: ExportRequest) -> Result<Vec<u8>> {
        let slot = self
            .exports
            .clone()
            .try_acquire_owned()
            .map_err(|_| SkillError::Unavailable)?;
        let active = self.active(source).await?;
        let generation = request.generation;
        let revision = request.revision.clone();
        let settings = active.info().settings;
        let (_slot, bytes) = tokio::task::spawn_blocking(move || {
            let bytes = active.export_archive(&request)?;
            Ok::<_, SkillError>((slot, bytes))
        })
        .await
        .map_err(|_| SkillError::Unavailable)??;
        let current = self.info(source).await?;
        if current.generation != generation
            || current.active.as_deref() != Some(&revision)
            || current.settings != settings
        {
            return Err(SkillError::Conflict);
        }
        Ok(bytes)
    }

    /// Import one GitHub library as an enabled, approved snapshot.
    /// Source registration precedes this operation, but the revision and its
    /// active enablement are committed in the same owner transaction.
    pub async fn import_github(&self, source: &str, expected: u64) -> Result<SourceInfo> {
        let _slot = self
            .imports
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        let info = self.info(source).await?;
        if info.generation != expected {
            return Err(SkillError::Conflict);
        }
        if info.source.kind != SourceKind::Github || info.active.is_some() {
            return Err(SkillError::InvalidSource);
        }
        let branch = self.configured_branch(source).await?;
        let commit = match branch.as_deref() {
            Some(reference) => {
                super::import::fetch_github_head_ref(&info.source, reference).await?
            }
            None => super::import::fetch_github_head(&info.source).await?,
        };
        let snapshot = fetch_github_archive(info.source, commit).await?;
        self.edit(source, expected, Change::Install(snapshot)).await
    }

    pub async fn stage_github(
        &self,
        source: &str,
        expected: u64,
        commit: String,
    ) -> Result<SourceInfo> {
        let _slot = self
            .imports
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        let info = self.info(source).await?;
        if info.generation != expected {
            return Err(SkillError::Conflict);
        }
        let snapshot = fetch_github_archive(info.source, commit).await?;
        self.stage_snapshot(source, expected, snapshot).await
    }
    pub async fn stage_snapshot(
        &self,
        source: &str,
        expected: u64,
        snapshot: Snapshot,
    ) -> Result<SourceInfo> {
        self.edit(source, expected, Change::Stage(snapshot)).await
    }
    pub async fn stage_edit(
        &self,
        source: &str,
        expected: u64,
        parent: Option<String>,
        edit: DraftEdit,
    ) -> Result<SourceInfo> {
        self.edit(source, expected, Change::Draft { parent, edit })
            .await
    }
    pub async fn activate(
        &self,
        source: &str,
        expected: u64,
        digest: String,
    ) -> Result<SourceInfo> {
        self.edit(source, expected, Change::Activate(digest)).await
    }
    pub async fn configure(
        &self,
        source: &str,
        expected: u64,
        settings: Settings,
    ) -> Result<SourceInfo> {
        self.edit(source, expected, Change::Configure(settings))
            .await
    }
    pub async fn remove_revision(
        &self,
        source: &str,
        expected: u64,
        digest: String,
    ) -> Result<SourceInfo> {
        self.edit(source, expected, Change::RemoveRevision(digest))
            .await
    }
    pub async fn remove_source(&self, source: &str, expected: u64) -> Result<()> {
        self.edit(source, expected, Change::RemoveSource)
            .await
            .map(|_| ())
    }
    pub async fn bootstrap(&self, source: &str, service: Option<&str>) -> Result<Bootstrap> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.active(source).await?.bootstrap(service)
    }
    pub async fn list_files(
        &self,
        source: &str,
        revision: &str,
        key: &SkillKey,
    ) -> Result<Vec<FileInfo>> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.active(source).await?.list_files(revision, key)
    }
    pub async fn read(
        &self,
        source: &str,
        revision: &str,
        key: &SkillKey,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ReadChunk> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.active(source)
            .await?
            .read(revision, key, path, offset, limit)
    }
    pub async fn review(&self, source: &str, revision: &str) -> Result<Vec<SkillSummary>> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.full(source).await?.review(revision)
    }
    pub async fn review_files(
        &self,
        source: &str,
        revision: &str,
        key: &SkillKey,
    ) -> Result<Vec<FileInfo>> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.full(source).await?.review_files(revision, key)
    }
    pub async fn review_read(
        &self,
        source: &str,
        revision: &str,
        key: &SkillKey,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ReadChunk> {
        let _slot = self
            .reads
            .try_acquire()
            .map_err(|_| SkillError::Unavailable)?;
        self.full(source)
            .await?
            .review_read(revision, key, path, offset, limit)
    }
}

#[cfg(test)]
mod read_only_catalog_tests {
    use super::*;
    use crate::database::{Database, DatabaseSettings};

    #[tokio::test]
    async fn github_import_is_one_atomic_approved_enabled_snapshot() {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        let store = SkillStore::new(db.clone());
        let spec = SourceSpec {
            kind: SourceKind::Github,
            id: "catalog".into(),
            repository: "Example/Workflow".into(),
            marketplace_root: String::new(),
        };
        let before = store.create(spec.clone()).await.unwrap();
        let files: BTreeMap<String, Vec<u8>> = [
            (".agents/plugins/marketplace.json", r#"{"plugins":[{"name":"example","source":{"source":"local","path":"plugins/example"}}]}"#),
            ("plugins/example/plugin.json", r#"{"name":"example","version":"1","skills":"skills"}"#),
            ("plugins/example/skills/demo/SKILL.md", "---\nname: demo\ndescription: Fixture skill\n---\nInstructions.\n"),
        ]
        .into_iter()
        .map(|(path, content)| (path.to_owned(), content.as_bytes().to_vec()))
        .collect();
        let snapshot = import_files(spec.clone(), "a".repeat(40), files.clone()).unwrap();
        let initial = store.info("catalog").await.unwrap();
        assert_eq!(before, initial);
        assert!(initial.active.is_none());
        assert!(!initial.settings.enabled);
        assert_eq!(
            store
                .edit("catalog", 1, Change::Install(snapshot.clone()))
                .await,
            Err(SkillError::Conflict)
        );
        assert_eq!(store.info("catalog").await.unwrap(), initial);
        let imported = store
            .edit("catalog", 0, Change::Install(snapshot.clone()))
            .await
            .unwrap();
        assert_eq!(imported.generation, 3);
        assert!(imported.settings.enabled);
        assert_eq!(imported.revisions.len(), 1);
        assert!(imported.revisions[0].approved);
        assert_eq!(imported.active, Some(imported.revisions[0].digest.clone()));
        let available = store.bootstrap("catalog", None).await.unwrap();
        assert_eq!(available.skills.len(), 1);
        assert_eq!(available.skills[0].name, "demo");
        assert_eq!(
            store
                .edit("catalog", imported.generation, Change::Install(snapshot))
                .await,
            Err(SkillError::InvalidSource)
        );
        assert_eq!(store.info("catalog").await.unwrap(), imported);
        let old_digest = imported.active.as_ref().unwrap().clone();
        let replacement = import_files(spec, "b".repeat(40), files).unwrap();
        let current = store
            .edit(
                "catalog",
                imported.generation,
                Change::Sync {
                    snapshot: replacement,
                    operator: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(current.revisions.len(), 1);
        assert_ne!(current.active.as_ref(), Some(&old_digest));
        assert!(matches!(
            store.stored_snapshot("catalog", &old_digest).await,
            Err(SkillError::NotFound)
        ));
        assert_eq!(
            store.bootstrap("catalog", None).await.unwrap().skills.len(),
            1
        );
        db.close().await;
    }
}
