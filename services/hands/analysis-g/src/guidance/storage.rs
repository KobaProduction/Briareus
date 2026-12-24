use super::*;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeMap;
use tokio::sync::Mutex;

pub(crate) async fn prepare(tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<()> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS analysis_g.guidance (
        owner_key TEXT NOT NULL CHECK (owner_key <> ''), target TEXT NOT NULL,
        entries TEXT NOT NULL, PRIMARY KEY(owner_key, target));
        CREATE TABLE IF NOT EXISTS analysis_g.guidance_audit (
        changed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
        owner_key TEXT NOT NULL CHECK (owner_key <> ''), target TEXT NOT NULL,
        entry_count INTEGER NOT NULL,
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
async fn read_rows(
    pool: &PgPool,
    actor: &Actor,
    targets: &[String],
) -> Result<Vec<(String, String)>, ErrorData> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT target,entries FROM analysis_g.guidance
             WHERE owner_key=$1 AND target=ANY($2::text[])",
    )
    .bind(&actor.key)
    .bind(targets)
    .fetch_all(pool)
    .await
    .map_err(|_| unavailable())?;
    Ok(rows)
}

async fn insert_audit(
    tx: &mut Transaction<'_, Postgres>,
    actor: &Actor,
    target: &str,
    count: usize,
) -> Result<(), ErrorData> {
    sqlx::query(
        "INSERT INTO analysis_g.guidance_audit
            (owner_key,target,entry_count) VALUES($1,$2,$3)",
    )
    .bind(&actor.key)
    .bind(target)
    .bind(count as i32)
    .execute(&mut **tx)
    .await
    .map_err(|_| unavailable())?;
    Ok(())
}

async fn write_rows(
    pool: &PgPool,
    actor: &Actor,
    target: &str,
    entries: &[Item],
) -> Result<(), ErrorData> {
    let raw = serde_json::to_string(&entries).map_err(|_| invalid())?;
    let mut tx = pool.begin().await.map_err(|_| unavailable())?;
    sqlx::query(
        "INSERT INTO analysis_g.guidance(owner_key,target,entries)
             VALUES ($1,$2,$3) ON CONFLICT (owner_key,target) DO UPDATE
             SET entries=EXCLUDED.entries",
    )
    .bind(&actor.key)
    .bind(target)
    .bind(raw)
    .execute(&mut *tx)
    .await
    .map_err(|_| unavailable())?;
    insert_audit(&mut tx, actor, target, entries.len()).await?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(())
}

fn decode_rows(rows: Vec<(String, String)>) -> Result<BTreeMap<String, Snapshot>, ErrorData> {
    let mut result = BTreeMap::new();
    for (target, raw) in rows {
        let entries: Vec<Item> = serde_json::from_str(&raw).map_err(|_| unavailable())?;
        if !valid(&entries) {
            return Err(unavailable());
        }
        result.insert(target, Snapshot { entries });
    }
    Ok(result)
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
        let rows = read_rows(pool, actor, targets).await?;
        decode_rows(rows)
    }

    pub async fn replace(
        &self,
        actor: &Actor,
        target: &str,
        entries: Vec<Item>,
    ) -> Result<(), ErrorData> {
        if !valid(&entries) {
            return Err(invalid());
        }
        let Some(pool) = &self.pool else {
            let mut rows = self.fixture.lock().await;
            let key = (actor.key.clone(), target.into());
            rows.insert(key, Snapshot { entries });
            return Ok(());
        };
        write_rows(pool, actor, target, &entries).await?;
        Ok(())
    }
}
