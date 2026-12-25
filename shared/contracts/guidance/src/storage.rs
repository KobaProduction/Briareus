//! Hand-owned persistent user guidance. The caller supplies its own PostgreSQL
//! pool and schema; this module never opens an independent database connection.
use crate::instructions::{Item, Snapshot, valid};
use sqlx::{AssertSqlSafe, PgPool, Postgres, Transaction};
use std::collections::BTreeMap;

#[derive(Clone)]
pub struct GuidanceRepository {
    pool: PgPool,
    table: String,
    audit: String,
}

fn decode_guidance(rows: Vec<(String, String)>) -> Result<BTreeMap<String, Snapshot>, sqlx::Error> {
    let mut result = BTreeMap::new();
    for (target, raw) in rows {
        let entries: Vec<Item> =
            serde_json::from_str(&raw).map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
        if !valid(&entries) {
            return Err(sqlx::Error::Decode("invalid persisted guidance".into()));
        }
        result.insert(target, Snapshot { entries });
    }
    Ok(result)
}

impl GuidanceRepository {
    /// A schema is an owner identity, not a caller-controlled SQL identifier.
    pub fn new(pool: PgPool, schema: &str) -> Result<Self, &'static str> {
        if schema.is_empty()
            || !schema
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
            || !schema.as_bytes()[0].is_ascii_lowercase()
        {
            return Err("invalid Hand schema");
        }
        Ok(Self {
            pool,
            table: format!("{schema}.agent_guidance"),
            audit: format!("{schema}.agent_guidance_events"),
        })
    }

    /// Run inside the owning Hand's migration transaction.
    pub async fn prepare(&self, tx: &mut Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
        let ddl = format!(
            "CREATE TABLE IF NOT EXISTS {} (owner_key TEXT NOT NULL CHECK(owner_key <> ''), target TEXT NOT NULL, entries TEXT NOT NULL, PRIMARY KEY(owner_key,target));
             CREATE TABLE IF NOT EXISTS {} (changed_at TIMESTAMPTZ NOT NULL DEFAULT now(), owner_key TEXT NOT NULL CHECK(owner_key <> ''), target TEXT NOT NULL, entry_count INTEGER NOT NULL, event_id BIGSERIAL PRIMARY KEY)",
            self.table, self.audit
        );
        sqlx::raw_sql(AssertSqlSafe(ddl.as_str()))
            .execute(&mut **tx)
            .await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS public.agent_guidance_configuration (id BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK(id), max_chars INTEGER NOT NULL CHECK(max_chars BETWEEN 1 AND 1000000))")
            .execute(&mut **tx).await?;
        sqlx::query("INSERT INTO public.agent_guidance_configuration(id,max_chars) VALUES(TRUE,8000) ON CONFLICT(id) DO NOTHING")
            .execute(&mut **tx).await?;
        Ok(())
    }

    /// One authoritative setting for all Hands on this node; read live, no process ENV.
    pub async fn limit(&self) -> Result<usize, sqlx::Error> {
        let (limit,): (i32,) = sqlx::query_as(
            "SELECT max_chars FROM public.agent_guidance_configuration WHERE id=TRUE",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(limit as usize)
    }

    async fn usage_in_schema(&self, schema: &str) -> Result<usize, sqlx::Error> {
        let query = format!("SELECT owner_key,entries FROM {schema}.agent_guidance");
        let rows: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(query.as_str()))
            .fetch_all(&self.pool)
            .await?;
        let mut owners = BTreeMap::<String, usize>::new();
        for (owner, raw) in rows {
            let entries: Vec<Item> =
                serde_json::from_str(&raw).map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
            *owners.entry(owner).or_default() += crate::budget::used(&entries);
        }
        let base = owners.remove("__base__").unwrap_or(0);
        let user = owners.values().copied().max().unwrap_or(0);
        Ok(base.saturating_add(user))
    }

    async fn largest_existing_combination(&self) -> Result<usize, sqlx::Error> {
        let schemas: Vec<(String,)> = sqlx::query_as(
            "SELECT table_schema FROM information_schema.tables WHERE table_name='agent_guidance' AND table_type='BASE TABLE'")
            .fetch_all(&self.pool).await?;
        let mut largest = 0;
        for (schema,) in schemas {
            if Self::new(self.pool.clone(), &schema).is_err() {
                continue;
            }
            let usage = self.usage_in_schema(&schema).await?;
            largest = largest.max(usage);
        }
        Ok(largest)
    }

    pub async fn set_limit(&self, value: usize) -> Result<(), sqlx::Error> {
        if !crate::budget::valid_limit(value) {
            return Err(sqlx::Error::Decode(
                "invalid guidance character limit".into(),
            ));
        }
        if value < self.largest_existing_combination().await? {
            return Err(sqlx::Error::Decode(
                "limit below existing prompt usage".into(),
            ));
        }
        sqlx::query("UPDATE public.agent_guidance_configuration SET max_chars=$1 WHERE id=TRUE")
            .bind(value as i32)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn read(
        &self,
        owner: &str,
        targets: &[String],
    ) -> Result<BTreeMap<String, Snapshot>, sqlx::Error> {
        let query = format!(
            "SELECT target,entries FROM {} WHERE owner_key=$1 AND target=ANY($2::text[])",
            self.table
        );
        let rows: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(query.as_str()))
            .bind(owner)
            .bind(targets)
            .fetch_all(&self.pool)
            .await?;
        decode_guidance(rows)
    }

    async fn persist_audit(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        owner: &str,
        target: &str,
        count: i32,
    ) -> Result<(), sqlx::Error> {
        let audit = format!(
            "INSERT INTO {} (owner_key,target,entry_count) VALUES($1,$2,$3)",
            self.audit
        );
        sqlx::query(AssertSqlSafe(audit.as_str()))
            .bind(owner)
            .bind(target)
            .bind(count)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn persist_update(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        owner: &str,
        target: &str,
        payload: (String, i32),
    ) -> Result<(), sqlx::Error> {
        let (raw, count) = payload;
        let update = format!(
            "INSERT INTO {} (owner_key,target,entries) VALUES($1,$2,$3) ON CONFLICT(owner_key,target) DO UPDATE SET entries=EXCLUDED.entries",
            self.table
        );
        sqlx::query(AssertSqlSafe(update.as_str()))
            .bind(owner)
            .bind(target)
            .bind(raw)
            .execute(&mut **tx)
            .await?;
        self.persist_audit(tx, owner, target, count).await?;
        Ok(())
    }

    pub async fn usage_by_owner(&self, base: bool) -> Result<BTreeMap<String, usize>, sqlx::Error> {
        let sql = format!(
            "SELECT owner_key, entries FROM {} WHERE (owner_key='__base__')=$1",
            self.table
        );
        let rows: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(sql.as_str()))
            .bind(base)
            .fetch_all(&self.pool)
            .await?;
        let mut totals = BTreeMap::new();
        for (owner, raw) in rows {
            let entries: Vec<Item> =
                serde_json::from_str(&raw).map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
            *totals.entry(owner).or_insert(0) += crate::budget::used(&entries);
        }
        Ok(totals)
    }

    pub async fn replace(
        &self,
        owner: &str,
        target: &str,
        entries: &[Item],
    ) -> Result<(), sqlx::Error> {
        if owner.is_empty() || !valid(entries) {
            return Err(sqlx::Error::Decode("invalid guidance update".into()));
        }
        let raw =
            serde_json::to_string(entries).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let mut tx = self.pool.begin().await?;
        self.persist_update(&mut tx, owner, target, (raw, entries.len() as i32))
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
