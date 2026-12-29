use crate::{Action, Job, Plan, Run, db, idle};
use anyhow::{Result, ensure};
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::watch;

pub(crate) const LEASE: i64 = 60_000;
pub type Guard = fn(&Job, &Action) -> bool;
#[derive(Clone)]
pub struct Queue(Arc<State>);
struct State {
    pool: PgPool,
    owner: &'static str,
    guard: Guard,
    instance: String,
    publisher_seen: std::sync::Mutex<Option<std::time::Instant>>,
    wake: watch::Sender<()>,
    publish: watch::Sender<()>,
}
/// Prepared cancellation of one resource family. Dropping this value rolls
/// back all cancellations if the owner fails to reset the external resource.
pub struct PreparedReset {
    queue: Queue,
    tx: db::Tx<'static>,
}
impl PreparedReset {
    pub async fn commit(self) -> Result<()> {
        self.queue.commit(self.tx).await
    }
}

impl Queue {
    pub async fn open(owner: &'static str, guard: Guard) -> Result<Option<Self>> {
        let Ok(password) = std::env::var("POSTGRES_PASSWORD") else {
            ensure!(
                std::env::var("DEPLOYMENT_ENVIRONMENT")
                    .unwrap_or_default()
                    .is_empty(),
                "scheduler requires PostgreSQL"
            );
            return Ok(None);
        };
        ensure!(!password.is_empty(), "empty PostgreSQL password");
        Ok(Some(Self::new(
            db::pool(owner, password).await?,
            owner,
            guard,
        )))
    }
    pub(crate) fn new(pool: PgPool, owner: &'static str, guard: Guard) -> Self {
        Self(Arc::new(State {
            pool,
            owner,
            guard,
            instance: uuid::Uuid::new_v4().to_string(),
            publisher_seen: Default::default(),
            wake: watch::channel(()).0,
            publish: watch::channel(()).0,
        }))
    }
    pub fn owner(&self) -> &'static str {
        self.0.owner
    }
    pub(crate) fn instance(&self) -> &str {
        &self.0.instance
    }
    pub(crate) fn mark_publisher(&self) {
        *self
            .0
            .publisher_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }

    pub(crate) async fn ensure_publisher(&self) -> Result<()> {
        let Ok(url) = std::env::var("VALKEY_URL") else {
            return Ok(());
        };
        let recent = self
            .0
            .publisher_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|at| at.elapsed().as_secs() < 45);
        if !recent {
            crate::signal::register(self, &url)
                .await
                .map_err(|_| std::io::Error::other("scheduler publisher unavailable"))?;
        }
        Ok(())
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.0.pool
    }
    pub(crate) fn changes(&self) -> watch::Receiver<()> {
        self.0.wake.subscribe()
    }
    pub(crate) fn publications(&self) -> watch::Receiver<()> {
        self.0.publish.subscribe()
    }
    pub(crate) fn wake(&self) {
        self.0.wake.send_replace(());
    }
    pub(crate) async fn commit(&self, tx: db::Tx<'static>) -> Result<()> {
        // A dropped request or lost COMMIT response may still leave a committed row.
        // Transfer ownership to a task so cancellation cannot suppress the wake.
        let queue = self.clone();
        tokio::spawn(async move {
            let result = tx.commit().await;
            queue.wake();
            queue.0.publish.send_replace(());
            result
        })
        .await??;
        Ok(())
    }
    pub(crate) async fn begin(&self) -> Result<(db::Tx<'static>, i64)> {
        db::begin(self.pool(), self.owner()).await
    }
    pub async fn list(&self) -> Result<Vec<Job>> {
        let values: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM scheduled_jobs
           ORDER BY due ASC NULLS LAST,updated_ms DESC,id LIMIT 2000",
        )
        .fetch_all(self.pool())
        .await?;
        values
            .iter()
            .map(|s| Ok(serde_json::from_str(s)?))
            .collect()
    }
    pub async fn history(&self, id: &str) -> Result<Vec<Run>> {
        db::history(self.pool(), id).await
    }
    pub async fn scoped_job(&self, kind: &str, key: &str) -> Result<Option<Job>> {
        let row: Option<String> = sqlx::query_scalar(
            "SELECT body FROM scheduled_jobs WHERE kind=$1 AND resource_id=$2 AND scope=$3",
        )
        .bind(kind)
        .bind(key)
        .bind(self.instance())
        .fetch_optional(self.pool())
        .await?;
        row.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
    }
    /// Fetch only the requested local resources for one owner snapshot.
    pub async fn scoped_jobs(&self, kind: &str, keys: &[String]) -> Result<BTreeMap<String, Job>> {
        if keys.is_empty() {
            return Ok(BTreeMap::new());
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT resource_id,body FROM scheduled_jobs
             WHERE scope=$1 AND kind=$2 AND resource_id=ANY($3)",
        )
        .bind(self.instance())
        .bind(kind)
        .bind(keys)
        .fetch_all(self.pool())
        .await?;
        rows.into_iter()
            .map(|(key, body)| Ok((key, serde_json::from_str(&body)?)))
            .collect()
    }

    pub async fn active(&self, kind: &str) -> Result<BTreeMap<String, i64>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT resource_id,body FROM scheduled_jobs WHERE kind=$1 AND due IS NOT NULL",
        )
        .bind(kind)
        .fetch_all(self.pool())
        .await?;
        rows.into_iter()
            .map(|(key, s)| Ok((key, serde_json::from_str::<Job>(&s)?.run_at)))
            .collect()
    }
    pub async fn backfill_limit(&self, kind: &str, cap: i64) -> Result<()> {
        let (mut tx, _) = self.begin().await?;
        sqlx::query("UPDATE scheduled_jobs SET body=jsonb_set(body::jsonb,'{cap}',to_jsonb($2::bigint))::text
                     WHERE kind=$1 AND body::jsonb->>'cap' IS NULL")
            .bind(kind).bind(cap).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn put(&self, job: Job, cap: i64) -> Result<()> {
        self.ensure_publisher().await?;
        self.insert(job, cap, false).await
    }
    pub async fn seed(&self, job: Job) -> Result<()> {
        self.insert(job, 1, true).await
    }
    async fn insert(&self, mut job: Job, cap: i64, seed: bool) -> Result<()> {
        let (mut tx, at) = self.begin().await?;
        self.reserve_kind(&mut tx, &job.kind).await?;
        let old = db::get(&mut tx, &job.kind, &job.resource_id, "").await?;
        job.execution.cap = Some(cap);
        if let Some(previous) = old.as_ref().filter(|_| seed) {
            if previous.status == "running" {
                return self.refresh_running(tx, previous, job.plan).await;
            }
            if !Self::prepare_seed(&mut job, previous, at)? {
                return Ok(());
            }
        }
        Self::prepare_replacement(&mut tx, &mut job, old, cap).await?;
        db::save(&mut tx, job, at, None).await?;
        self.commit(tx).await
    }

    async fn prepare_replacement(
        tx: &mut db::Tx<'_>,
        job: &mut Job,
        old: Option<Job>,
        cap: i64,
    ) -> Result<()> {
        Self::check_capacity(tx, job, old.as_ref(), cap).await?;
        if let Some(old) = old {
            ensure!(old.status != "running", "job running");
            job.id = old.id;
            job.created_at = old.created_at;
            job.revision = old.revision + 1;
        }
        Ok(())
    }

    async fn reserve_kind(&self, tx: &mut db::Tx<'_>, kind: &str) -> Result<()> {
        let available: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared(738211,hashtext($1))")
                .bind(format!("{}:{}", self.owner(), kind))
                .fetch_one(&mut **tx)
                .await?;
        ensure!(available, "reset in progress");
        Ok(())
    }
    async fn refresh_running(
        &self,
        mut tx: db::Tx<'static>,
        previous: &Job,
        plan: Plan,
    ) -> Result<()> {
        if previous.execution.custom || previous.plan == plan {
            return Ok(());
        }
        // Leave the active token and revision untouched. Renewal and
        // completion re-read this row under the worker's lease.
        let mut running = previous.clone();
        running.plan = plan;
        sqlx::query("UPDATE scheduled_jobs SET body=$1 WHERE id=$2")
            .bind(serde_json::to_string(&running)?)
            .bind(&running.id)
            .execute(&mut *tx)
            .await?;
        self.commit(tx).await
    }
    fn prepare_seed(job: &mut Job, previous: &Job, at: i64) -> Result<bool> {
        if previous.status == "cancelled" {
            return Ok(false);
        }
        if previous.execution.custom {
            if previous.status != "failed" {
                return Ok(false);
            }
            job.plan = previous.plan.clone();
            job.execution.custom = true;
        } else if previous.plan == job.plan && previous.active() {
            return Ok(false);
        }
        job.reschedule(job.plan.deadline(at)?);
        Ok(true)
    }
    async fn check_capacity(
        tx: &mut db::Tx<'_>,
        job: &Job,
        old: Option<&Job>,
        cap: i64,
    ) -> Result<()> {
        if !old.is_some_and(Job::active) {
            ensure!(db::count(tx, &job.kind).await? < cap, "job limit");
        }
        Ok(())
    }
    pub async fn cancel(&self, kind: &str, key: &str) -> Result<()> {
        let (mut tx, at) = self.begin().await?;
        let Some(mut job) = db::get(&mut tx, kind, key, "").await? else {
            return Ok(());
        };
        ensure!(job.status != "running", "job running");
        job.status = "cancelled".into();
        job.revision += 1;
        db::save(&mut tx, job, at, None).await?;
        self.commit(tx).await
    }
    pub async fn prepare_reset(&self, kind: &str) -> Result<PreparedReset> {
        // Keep only this kind reserved during the external reset. Never take
        // the general Hand lock here. Concurrent claims skip the locked rows.
        let mut tx = self.pool().begin().await?;
        let available: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(738211,hashtext($1))")
                .bind(format!("{}:{}", self.owner(), kind))
                .fetch_one(&mut *tx)
                .await?;
        ensure!(available, "reset in progress");
        Self::reset_rows(&mut tx, kind).await?;
        Ok(PreparedReset {
            queue: self.clone(),
            tx,
        })
    }
    async fn reset_rows(tx: &mut db::Tx<'_>, kind: &str) -> Result<()> {
        let at: i64 =
            sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
                .fetch_one(&mut **tx)
                .await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM scheduled_jobs WHERE kind=$1 AND scope='' AND status<>'completed' FOR UPDATE NOWAIT")
            .bind(kind).fetch_all(&mut **tx).await?;
        for body in rows {
            let mut j: Job = serde_json::from_str(&body)?;
            ensure!(j.status != "running", "job running");
            j.status = "cancelled".into();
            j.plan = Plan::Once { at: j.run_at };
            j.revision += 1;
            db::save(tx, j, at, None).await?;
        }
        Ok(())
    }
    pub async fn act(&self, id: &str, revision: i64, action: Action) -> Result<()> {
        if !matches!(action, Action::Cancel) {
            self.ensure_publisher().await?;
        }
        let (mut tx, at) = self.begin().await?;
        let body:String=sqlx::query_scalar("SELECT body FROM scheduled_jobs WHERE id=$1 AND revision=$2 AND status!='running' FOR UPDATE")
           .bind(id).bind(revision).fetch_one(&mut *tx).await?;
        let mut job: Job = serde_json::from_str(&body)?;
        self.check_action(&mut tx, &job, &action).await?;
        Self::apply_action(&mut job, action, at)?;
        job.revision += 1;
        db::save(&mut tx, job, at, None).await?;
        self.commit(tx).await
    }
    async fn check_action(&self, tx: &mut db::Tx<'_>, job: &Job, action: &Action) -> Result<()> {
        ensure!((self.0.guard)(job, action), "action forbidden");
        ensure!(
            job.active()
                || job.status == "failed"
                || job.plan.recurring()
                || (job.status == "suspended" && matches!(action, Action::Cancel)),
            "ended job"
        );
        if !job.active()
            && !matches!(action, Action::Cancel)
            && let Some(cap) = job.execution.cap
        {
            ensure!(db::count(tx, &job.kind).await? < cap, "job limit");
        }
        Ok(())
    }
    fn apply_action(job: &mut Job, action: Action, at: i64) -> Result<()> {
        job.manual = false;
        match action {
            Action::Run => {
                job.reschedule(at);
                job.manual = true;
            }
            Action::Cancel => {
                job.status = "cancelled".into();
                job.execution.cancelled_at = Some(at);
            }
            Action::Edit { plan } => Self::edit_plan(job, plan, at)?,
        }
        Ok(())
    }
    fn edit_plan(job: &mut Job, plan: Plan, at: i64) -> Result<()> {
        let base = if matches!(plan, Plan::Idle { .. }) {
            job.last_activity
        } else {
            at
        };
        job.reschedule(plan.deadline(base)?);
        job.plan = plan;
        job.resume = None;
        job.execution.custom = true;
        Ok(())
    }
    pub(crate) async fn flush_idle(
        &self,
        kind: &str,
        seconds: u64,
        entries: idle::Batch,
    ) -> Result<idle::Batch> {
        let mut remaining = BTreeMap::new();
        let (mut tx, at) = self.begin().await?;
        let mut changed = false;
        for (key, (touched, generation)) in entries {
            let old = db::get(&mut tx, kind, &key, self.instance()).await?;
            if Self::busy(old.as_ref()) {
                remaining.insert(key, (touched, generation));
                continue;
            }
            let activity = (touched, generation.as_str());
            if let Some(mut job) = idle::update(old, kind, &key, activity, seconds)? {
                job.execution.instance = self.instance().into();
                db::save(&mut tx, job, at, None).await?;
                changed = true;
            }
        }
        self.commit_batch(tx, changed).await?;
        Ok(remaining)
    }
    // The current handler may finish while another session is opened under this key.
    fn busy(old: Option<&Job>) -> bool {
        old.is_some_and(|job| job.status == "running")
    }
    async fn commit_batch(&self, tx: db::Tx<'static>, changed: bool) -> Result<()> {
        if changed {
            self.commit(tx).await?
        } else {
            tx.commit().await?
        }
        Ok(())
    }
}
