//! Durable, idempotent inbox for independently verified GitHub delivery events.
//! This is an event-driven retry queue, not a periodic GitHub source poll.
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Result, SkillError, SkillStore, database::Database, git_commit, slug};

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

impl SkillStore {
    /// A signed event is accepted only after it becomes durable.
    /// Redelivery of an existing completed event is a no-op; a failed event can be requeued.
    pub async fn enqueue_webhook(
        &self,
        delivery: &str,
        source: &str,
        run: i64,
        sha: &str,
        config_revision: i64,
    ) -> Result<bool> {
        if !valid_delivery(delivery)
            || !slug(source)
            || run <= 0
            || !git_commit(sha)
            || config_revision <= 0
        {
            return Err(SkillError::InvalidSource);
        }
        let current = now();
        let delete =
            "DELETE FROM skill_webhook_deliveries WHERE status='succeeded' AND received_at < $1";
        let count = "SELECT count(*) FROM skill_webhook_deliveries WHERE status IN ('pending','processing')";
        let insert = "INSERT INTO skill_webhook_deliveries (delivery_id,source_id,run_id,head_sha,config_revision,status,received_at,next_attempt_at) VALUES ($1,$2,$3,$4,$5,'pending',$6,$6) ON CONFLICT(delivery_id) DO NOTHING";
        macro_rules! enqueue {
            ($pool:expr) => {{
                sqlx::query(delete).bind(current - RETENTION_SECONDS).execute($pool).await.map_err(storage)?;
                let pending: i64 = sqlx::query_scalar(count).fetch_one($pool).await.map_err(storage)?;
                if pending >= MAX_PENDING {
                    return Err(SkillError::Limit);
                }
                let inserted = sqlx::query(insert)
                    .bind(delivery).bind(source).bind(run).bind(sha).bind(config_revision).bind(current)
                    .execute($pool).await.map_err(storage)?.rows_affected();
                if inserted == 0 {
                    let row: (String, i64, String, i64, String) = sqlx::query_as(
                        "SELECT source_id,run_id,head_sha,config_revision,status FROM skill_webhook_deliveries WHERE delivery_id=$1"
                    ).bind(delivery).fetch_one($pool).await.map_err(storage)?;
                    if row.0 != source || row.1 != run || row.2 != sha || row.3 != config_revision {
                        return Err(SkillError::Integrity);
                    }
                    if row.4 == "failed" {
                        sqlx::query("UPDATE skill_webhook_deliveries SET status='pending',attempts=0,next_attempt_at=$1,last_error='' WHERE delivery_id=$2 AND status='failed'")
                            .bind(current).bind(delivery).execute($pool).await.map_err(storage)?;
                        true
                    } else { false }
                } else { true }
            }};
        }
        Ok(match &self.db {
            Database::Postgres(pool) => enqueue!(pool),
            Database::Sqlite(pool) => enqueue!(pool),
        })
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
        macro_rules! claim {
            ($pool:expr) => {{
                let candidates: Vec<(String, String, String, i64, i64)> = sqlx::query_as(select)
                    .bind(current)
                    .fetch_all($pool)
                    .await
                    .map_err(storage)?;
                let mut claimed = None;
                for (id, source, head_sha, config_revision, attempts) in candidates {
                    let changed = sqlx::query(update)
                        .bind(&id)
                        .bind(current + LEASE_SECONDS)
                        .bind(current)
                        .execute($pool)
                        .await
                        .map_err(storage)?
                        .rows_affected();
                    if changed == 1 {
                        claimed = Some(WebhookJob {
                            delivery_id: id,
                            source_id: source,
                            head_sha,
                            config_revision,
                            attempts: attempts + 1,
                        });
                        break;
                    }
                }
                claimed
            }};
        }
        Ok(match &self.db {
            Database::Postgres(pool) => claim!(pool),
            Database::Sqlite(pool) => claim!(pool),
        })
    }

    /// Mark success or bounded failure, conditional on the claim generation.
    pub async fn finish_webhook(&self, job: &WebhookJob, error: Option<&str>) -> Result<()> {
        let permanent = job.attempts >= MAX_ATTEMPTS
            || matches!(
                error,
                Some(
                    "source_disabled"
                        | "revision_limit"
                        | "invalid_source"
                        | "configuration_changed"
                )
            );
        let status = match (error, permanent) {
            (None, _) => "succeeded",
            (Some(_), true) => "failed",
            _ => "pending",
        };
        let pause = 30i64.saturating_mul(2i64.saturating_pow(job.attempts.min(8) as u32));
        let next = now().saturating_add(pause);
        let query = "UPDATE skill_webhook_deliveries SET status=$1,lease_until=0,next_attempt_at=$2,last_error=$3 WHERE delivery_id=$4 AND status='processing' AND attempts=$5";
        macro_rules! finish {
            ($pool:expr) => {{
                sqlx::query(query)
                    .bind(status)
                    .bind(next)
                    .bind(error.unwrap_or(""))
                    .bind(&job.delivery_id)
                    .bind(job.attempts)
                    .execute($pool)
                    .await
                    .map_err(storage)?
                    .rows_affected()
            }};
        }
        let updated = match &self.db {
            Database::Postgres(pool) => finish!(pool),
            Database::Sqlite(pool) => finish!(pool),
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
    use crate::database::{Database, DatabaseSettings};

    #[tokio::test]
    async fn deduplicates_success_and_reclaims_expired_events() {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        let store = SkillStore::new(db.clone());
        store
            .create(crate::SourceSpec {
                id: "ai-agent-workflow".into(),
                kind: crate::SourceKind::Github,
                repository: "Example/Skills".into(),
                marketplace_root: String::new(),
            })
            .await
            .unwrap();
        let id = "843ca217-72b4-4a59-af39-11e508a63421";
        let sha = "0123456789012345678901234567890123456789";
        assert!(
            store
                .enqueue_webhook(id, "ai-agent-workflow", 101, sha, 1)
                .await
                .unwrap()
        );
        assert!(
            !store
                .enqueue_webhook(id, "ai-agent-workflow", 101, sha, 1)
                .await
                .unwrap()
        );
        assert_eq!(store.webhook_pending_count().await.unwrap(), 1);
        let job = store.claim_webhook().await.unwrap().unwrap();
        assert_eq!(job.source_id, "ai-agent-workflow");
        assert_eq!(job.attempts, 1);
        assert!(store.claim_webhook().await.unwrap().is_none());
        store.finish_webhook(&job, None).await.unwrap();
        assert_eq!(store.webhook_pending_count().await.unwrap(), 0);
        assert!(
            !store
                .enqueue_webhook(id, "ai-agent-workflow", 101, sha, 1)
                .await
                .unwrap()
        );
        assert!(store.claim_webhook().await.unwrap().is_none());
        assert_eq!(
            store
                .enqueue_webhook(id, "ai-agent-workflow", 102, sha, 1)
                .await,
            Err(SkillError::Integrity)
        );
        db.close().await;
    }
}
