use super::*;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeMap;
use tokio::sync::Mutex;

pub(crate) async fn prepare(tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<()> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS analysis_g.guidance (
        owner_key TEXT NOT NULL CHECK (owner_key <> ''), target TEXT NOT NULL,
        revision BIGINT NOT NULL CHECK (revision > 0),
        entries TEXT NOT NULL, PRIMARY KEY(owner_key, target));
        CREATE TABLE IF NOT EXISTS analysis_g.guidance_audit (
        changed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
        owner_key TEXT NOT NULL CHECK (owner_key <> ''), target TEXT NOT NULL,
        revision BIGINT NOT NULL, entry_count INTEGER NOT NULL,
        event_id BIGSERIAL PRIMARY KEY);",
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Clone, Default)]
pub(super) struct Repository {
    pool: Option<PgPool>,
    fixture: Arc<Mutex<BTreeMap<(String, String), Snapshot>>>,
}

fn unavailable() -> ErrorData {
    ErrorData::internal_error("Guidance unavailable", None)
}
impl Repository {
    pub fn from_store(store: &Store) -> Self {
        let pool = match store {
            Store::Postgres(pool) => Some(pool.clone()),
            Store::Fixture(_) => None,
        };
        Self {
            pool,
            ..Default::default()
        }
    }

    pub async fn read(
        &self,
        actor: &Actor,
        targets: &[String],
    ) -> Result<BTreeMap<String, Snapshot>, ErrorData> {
        let Some(pool) = &self.pool else {
            let map = self.fixture.lock().await;
            return Ok(targets
                .iter()
                .filter_map(|target| {
                    let row = map.get(&(actor.key.clone(), target.clone()))?;
                    Some((target.clone(), row.clone()))
                })
                .collect());
        };
        let rows: Vec<(String, i64, String)> = sqlx::query_as(
            "SELECT target,revision,entries FROM analysis_g.guidance
             WHERE owner_key=$1 AND target=ANY($2::text[])",
        )
        .bind(&actor.key)
        .bind(targets)
        .fetch_all(pool)
        .await
        .map_err(|_| unavailable())?;
        let mut result = BTreeMap::new();
        for (target, revision, raw) in rows {
            let entries: Vec<Item> = serde_json::from_str(&raw).map_err(|_| unavailable())?;
            if !valid(&entries) {
                return Err(unavailable());
            }
            result.insert(target, Snapshot { revision, entries });
        }
        Ok(result)
    }

    pub async fn replace(
        &self,
        actor: &Actor,
        target: &str,
        expected: i64,
        entries: Vec<Item>,
    ) -> Result<Option<i64>, ErrorData> {
        if expected < 0 || !valid(&entries) {
            return Err(invalid());
        }
        let revision = expected.checked_add(1).ok_or_else(invalid)?;
        let Some(pool) = &self.pool else {
            let mut rows = self.fixture.lock().await;
            let key = (actor.key.clone(), target.into());
            if rows.get(&key).map_or(0, |row| row.revision) != expected {
                return Ok(None);
            }
            rows.insert(key, Snapshot { revision, entries });
            return Ok(Some(revision));
        };
        let raw = serde_json::to_string(&entries).map_err(|_| invalid())?;
        let mut tx = pool.begin().await.map_err(|_| unavailable())?;
        let sql = if expected == 0 {
            "INSERT INTO analysis_g.guidance(owner_key,target,revision,entries)
             VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING"
        } else {
            "UPDATE analysis_g.guidance SET revision=$3, entries=$4
             WHERE owner_key=$1 AND target=$2 AND revision=$3-1"
        };
        let result = sqlx::query(sql)
            .bind(&actor.key)
            .bind(target)
            .bind(revision)
            .bind(raw)
            .execute(&mut *tx)
            .await
            .map_err(|_| unavailable())?;
        if result.rows_affected() != 1 {
            return Ok(None);
        }
        sqlx::query(
            "INSERT INTO analysis_g.guidance_audit
            (owner_key,target,revision,entry_count) VALUES($1,$2,$3,$4)",
        )
        .bind(&actor.key)
        .bind(target)
        .bind(revision)
        .bind(entries.len() as i32)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
        tx.commit().await.map_err(|_| unavailable())?;
        Ok(Some(revision))
    }
}
