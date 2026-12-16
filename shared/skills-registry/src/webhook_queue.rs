//! Durable, idempotent inbox for independently verified GitHub delivery events.
//! This is an event-driven retry queue, not a periodic GitHub source poll.
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Result, SkillError, SkillStore, database::Database, git_commit, slug};
use sqlx::{Database as SqlxDatabase, Pool};

const MAX_PENDING: i64 = 256;
const MAX_ATTEMPTS: i64 = 5;
const RETENTION_SECONDS: i64 = 30 * 24 * 60 * 60;
const LEASE_SECONDS: i64 = 120;

#[derive(Clone, Debug)]
pub struct WebhookJob {
    pub delivery_id: String,
    pub source_id: String,
    pub head_sha: String,
    pub config_revision: i64,
    pub attempts: i64,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX))
}

fn storage(_: sqlx::Error) -> SkillError {
    SkillError::Storage
}

fn valid_delivery(value: &str) -> bool {
    value.len() <= 64
        && value.len() >= 16
        && value.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
}

#[derive(Clone, Copy)]
pub struct WebhookDelivery<'a> {
    pub delivery_id: &'a str,
    pub source_id: &'a str,
    pub run_id: i64,
    pub head_sha: &'a str,
    pub config_revision: i64,
}

fn validate_delivery(delivery: &WebhookDelivery<'_>) -> Result<()> {
    if !valid_delivery(delivery.delivery_id)
        || !slug(delivery.source_id)
        || delivery.run_id <= 0
        || !git_commit(delivery.head_sha)
        || delivery.config_revision <= 0
    {
        return Err(SkillError::InvalidSource);
    }
    Ok(())
}

struct FinishState<'a> {
    status: &'static str,
    next_attempt_at: i64,
    last_error: &'a str,
    delivery_id: &'a str,
    attempts: i64,
}

fn finish_state<'a>(job: &'a WebhookJob, error: Option<&'a str>) -> FinishState<'a> {
    let permanent = job.attempts >= MAX_ATTEMPTS
        || matches!(
            error,
            Some("source_disabled" | "revision_limit" | "invalid_source" | "configuration_changed")
        );
    let status = match (error, permanent) {
        (None, _) => "succeeded",
        (Some(_), true) => "failed",
        _ => "pending",
    };
    let pause = 30i64.saturating_mul(2i64.saturating_pow(job.attempts.min(8) as u32));
    FinishState {
        status,
        next_attempt_at: now().saturating_add(pause),
        last_error: error.unwrap_or(""),
        delivery_id: &job.delivery_id,
        attempts: job.attempts,
    }
}

type DeliveryRow = (String, i64, String, i64, String);

trait QueueConnection {
    async fn prune_successful(&mut self, cutoff: i64) -> Result<()>;
    async fn ensure_capacity(&mut self) -> Result<()>;
    async fn insert_delivery(
        &mut self,
        delivery: &WebhookDelivery<'_>,
        current: i64,
    ) -> Result<u64>;
    async fn existing_delivery(&mut self, delivery_id: &str) -> Result<DeliveryRow>;
    async fn requeue_failed(&mut self, delivery_id: &str, current: i64) -> Result<()>;
}

macro_rules! impl_queue_connection {
    ($connection:ty) => {
        impl QueueConnection for $connection {
            async fn prune_successful(&mut self, cutoff: i64) -> Result<()> {
                sqlx::query("DELETE FROM skill_webhook_deliveries WHERE status='succeeded' AND received_at < $1")
                    .bind(cutoff).execute(&mut *self).await.map_err(storage)?;
                Ok(())
            }

            async fn ensure_capacity(&mut self) -> Result<()> {
                let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM skill_webhook_deliveries WHERE status IN ('pending','processing')")
                    .fetch_one(&mut *self).await.map_err(storage)?;
                if pending >= MAX_PENDING { return Err(SkillError::Limit); }
                Ok(())
            }

            async fn insert_delivery(&mut self, delivery: &WebhookDelivery<'_>, current: i64) -> Result<u64> {
                let inserted = sqlx::query("INSERT INTO skill_webhook_deliveries (delivery_id,source_id,run_id,head_sha,config_revision,status,received_at,next_attempt_at) VALUES ($1,$2,$3,$4,$5,'pending',$6,$6) ON CONFLICT(delivery_id) DO NOTHING")
                    .bind(delivery.delivery_id).bind(delivery.source_id).bind(delivery.run_id)
                    .bind(delivery.head_sha).bind(delivery.config_revision).bind(current)
                    .execute(&mut *self).await.map_err(storage)?.rows_affected();
                Ok(inserted)
            }

            async fn existing_delivery(&mut self, delivery_id: &str) -> Result<DeliveryRow> {
                sqlx::query_as("SELECT source_id,run_id,head_sha,config_revision,status FROM skill_webhook_deliveries WHERE delivery_id=$1")
                    .bind(delivery_id).fetch_one(&mut *self).await.map_err(storage)
            }

            async fn requeue_failed(&mut self, delivery_id: &str, current: i64) -> Result<()> {
                sqlx::query("UPDATE skill_webhook_deliveries SET status='pending',attempts=0,next_attempt_at=$2,last_error='' WHERE delivery_id=$1 AND status='failed'")
                    .bind(delivery_id).bind(current).execute(&mut *self).await.map_err(storage)?;
                Ok(())
            }
        }
    };
}

impl_queue_connection!(sqlx::PgConnection);
impl_queue_connection!(sqlx::SqliteConnection);

fn verify_existing_delivery(row: &DeliveryRow, delivery: &WebhookDelivery<'_>) -> Result<()> {
    if row.0 != delivery.source_id
        || row.1 != delivery.run_id
        || row.2 != delivery.head_sha
        || row.3 != delivery.config_revision
    {
        return Err(SkillError::Integrity);
    }
    Ok(())
}

async fn enqueue_existing<C: QueueConnection>(
    connection: &mut C,
    delivery: &WebhookDelivery<'_>,
    current: i64,
) -> Result<bool> {
    let row = connection.existing_delivery(delivery.delivery_id).await?;
    verify_existing_delivery(&row, delivery)?;
    if row.4 != "failed" {
        return Ok(false);
    }
    connection
        .requeue_failed(delivery.delivery_id, current)
        .await?;
    Ok(true)
}

async fn enqueue_on_pool<DB>(
    pool: &Pool<DB>,
    delivery: &WebhookDelivery<'_>,
    current: i64,
) -> Result<bool>
where
    DB: SqlxDatabase,
    DB::Connection: QueueConnection,
{
    let mut connection = pool.acquire().await.map_err(storage)?;
    let connection = &mut *connection;
    connection
        .prune_successful(current - RETENTION_SECONDS)
        .await?;
    connection.ensure_capacity().await?;
    if connection.insert_delivery(delivery, current).await? != 0 {
        return Ok(true);
    }
    enqueue_existing(connection, delivery, current).await
}

macro_rules! claim_webhook {
    ($pool:expr, $current:expr, $select:expr, $update:expr) => {{
        let candidates: Vec<(String, String, String, i64, i64)> = sqlx::query_as($select)
            .bind($current)
            .fetch_all($pool)
            .await
            .map_err(storage)?;
        let mut claimed = None;
        for (delivery_id, source_id, head_sha, revision, attempts) in candidates {
            let updated = sqlx::query($update)
                .bind(&delivery_id)
                .bind($current + LEASE_SECONDS)
                .bind($current)
                .execute($pool)
                .await
                .map_err(storage)?
                .rows_affected();
            if updated == 1 {
                claimed = Some(WebhookJob {
                    delivery_id,
                    source_id,
                    head_sha,
                    config_revision: revision,
                    attempts: attempts + 1,
                });
                break;
            }
        }
        claimed
    }};
}

macro_rules! finish_webhook {
    ($pool:expr, $state:expr, $query:expr) => {
        sqlx::query($query)
            .bind(($state).status)
            .bind(($state).next_attempt_at)
            .bind(($state).last_error)
            .bind(($state).delivery_id)
            .bind(($state).attempts)
            .execute($pool)
            .await
            .map_err(storage)?
            .rows_affected()
    };
}

impl SkillStore {
    /// A signed event is accepted only after it becomes durable.
    /// Redelivery of an existing completed event is a no-op; a failed event can be requeued.
    pub async fn enqueue_webhook(&self, delivery: WebhookDelivery<'_>) -> Result<bool> {
        validate_delivery(&delivery)?;
        let current = now();
        match &self.db {
            Database::Postgres(pool) => enqueue_on_pool(pool, &delivery, current).await,
            Database::Sqlite(pool) => enqueue_on_pool(pool, &delivery, current).await,
        }
    }

    /// Current retry backlog, not historical audit data. Bounded by MAX_PENDING.
    pub async fn webhook_pending_count(&self) -> Result<u64> {
        let sql = "SELECT count(*) FROM skill_webhook_deliveries WHERE status IN ('pending','processing')";
        let count: i64 = match &self.db {
            Database::Postgres(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
            Database::Sqlite(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
        }
        .map_err(storage)?;
        u64::try_from(count).map_err(|_| SkillError::Integrity)
    }

    /// Claim one due delivery using an atomic compare-and-swap. Expired leases recover crashes.
    pub async fn claim_webhook(&self) -> Result<Option<WebhookJob>> {
        let current = now();
        let select = "SELECT delivery_id,source_id,head_sha,config_revision,attempts FROM skill_webhook_deliveries WHERE (status='pending' AND next_attempt_at<=$1) OR (status='processing' AND lease_until<$1) ORDER BY received_at LIMIT 4";
        let update = "UPDATE skill_webhook_deliveries SET status='processing',attempts=attempts+1,lease_until=$2 WHERE delivery_id=$1 AND ((status='pending' AND next_attempt_at<=$3) OR (status='processing' AND lease_until<$3))";
        Ok(match &self.db {
            Database::Postgres(pool) => claim_webhook!(pool, current, select, update),
            Database::Sqlite(pool) => claim_webhook!(pool, current, select, update),
        })
    }

    /// Mark success or bounded failure, conditional on the claim generation.
    pub async fn finish_webhook(&self, job: &WebhookJob, error: Option<&str>) -> Result<()> {
        let state = finish_state(job, error);
        let query = "UPDATE skill_webhook_deliveries SET status=$1,lease_until=0,next_attempt_at=$2,last_error=$3 WHERE delivery_id=$4 AND status='processing' AND attempts=$5";
        let updated = match &self.db {
            Database::Postgres(pool) => finish_webhook!(pool, &state, query),
            Database::Sqlite(pool) => finish_webhook!(pool, &state, query),
        };
        if updated != 1 {
            return Err(SkillError::Conflict);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SourceKind, SourceSpec,
        database::{Database, DatabaseSettings},
    };

    struct QueueFixture {
        db: Database,
        store: SkillStore,
    }

    impl QueueFixture {
        async fn start() -> Self {
            let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
                .await
                .unwrap();
            db.initialize_empty().await.unwrap();
            db.prepare_webhooks().await.unwrap();
            let store = SkillStore::new(db.clone());
            register_source(&store).await;
            Self { db, store }
        }

        fn delivery(run_id: i64, head_sha: &'static str) -> WebhookDelivery<'static> {
            WebhookDelivery {
                delivery_id: "843ca217-72b4-4a59-af39-11e508a63421",
                source_id: "catalog",
                run_id,
                head_sha,
                config_revision: 1,
            }
        }

        async fn enqueue(&self, run_id: i64) -> bool {
            self.store
                .enqueue_webhook(Self::delivery(
                    run_id,
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ))
                .await
                .unwrap()
        }

        async fn close(self) {
            self.db.close().await;
        }
    }

    async fn register_source(store: &SkillStore) {
        store
            .create(SourceSpec {
                id: "catalog".into(),
                kind: SourceKind::Github,
                repository: "Example/Workflow".into(),
                marketplace_root: String::new(),
            })
            .await
            .unwrap();
    }

    async fn assert_delivery_is_enqueued_once(fixture: &QueueFixture) {
        assert!(fixture.enqueue(101).await);
        assert!(!fixture.enqueue(101).await);
        assert_eq!(fixture.store.webhook_pending_count().await.unwrap(), 1);
    }

    async fn claim_delivery(fixture: &QueueFixture) -> WebhookJob {
        let job = fixture.store.claim_webhook().await.unwrap().unwrap();
        assert_eq!(job.attempts, 1);
        assert!(fixture.store.claim_webhook().await.unwrap().is_none());
        job
    }

    async fn assert_delivery_is_completed(fixture: &QueueFixture, job: &WebhookJob) {
        fixture.store.finish_webhook(job, None).await.unwrap();
        assert_eq!(fixture.store.webhook_pending_count().await.unwrap(), 0);
        assert!(!fixture.enqueue(101).await);
        assert!(fixture.store.claim_webhook().await.unwrap().is_none());
    }

    async fn assert_successful_delivery(fixture: &QueueFixture) {
        assert_delivery_is_enqueued_once(fixture).await;
        let job = claim_delivery(fixture).await;
        assert_delivery_is_completed(fixture, &job).await;
    }

    async fn assert_conflicting_redelivery(fixture: &QueueFixture) {
        assert_eq!(
            fixture
                .store
                .enqueue_webhook(QueueFixture::delivery(
                    102,
                    "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                ))
                .await,
            Err(SkillError::Integrity)
        );
    }

    #[tokio::test]
    async fn deduplicates_success_and_reclaims_expired_events() {
        let fixture = QueueFixture::start().await;
        assert_successful_delivery(&fixture).await;
        assert_conflicting_redelivery(&fixture).await;
        fixture.close().await;
    }
}
