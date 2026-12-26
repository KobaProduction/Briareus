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

fn sum_target_usage(rows: Vec<(String, String)>) -> Result<(usize, usize), sqlx::Error> {
    let mut base = 0;
    let mut users = BTreeMap::<String, usize>::new();
    for (owner, raw) in rows {
        let entries: Vec<Item> =
            serde_json::from_str(&raw).map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
        if owner == "__base__" {
            base += crate::budget::used(&entries);
        } else {
            *users.entry(owner).or_default() += crate::budget::used(&entries);
        }
    }
    Ok((base, users.values().copied().max().unwrap_or(0)))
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
        sqlx::query("ALTER TABLE public.agent_guidance_configuration ADD COLUMN IF NOT EXISTS default_chars INTEGER NOT NULL DEFAULT 200 CHECK(default_chars BETWEEN 1 AND 1000000)")
            .execute(&mut **tx).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS public.agent_guidance_target_limits (schema_name TEXT NOT NULL, target TEXT NOT NULL, max_chars INTEGER NOT NULL CHECK(max_chars BETWEEN 1 AND 1000000), PRIMARY KEY(schema_name,target))")
            .execute(&mut **tx).await?;
        Ok(())
    }

    /// One authoritative setting for all Hands on this node; read live, no process ENV.
    pub async fn limit(&self) -> Result<usize, sqlx::Error> {
        let (limit,): (i32,) = sqlx::query_as(
            "SELECT default_chars FROM public.agent_guidance_configuration WHERE id=TRUE",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(limit as usize)
    }

    pub async fn limit_for(&self, target: &str) -> Result<usize, sqlx::Error> {
        let schema = self
            .table
            .strip_suffix(".agent_guidance")
            .unwrap_or_default();
        let row: Option<(i32,)> = sqlx::query_as("SELECT max_chars FROM public.agent_guidance_target_limits WHERE schema_name=$1 AND target=$2")
            .bind(schema).bind(target).fetch_optional(&self.pool).await?;
        match row {
            Some((value,)) => Ok(value as usize),
            None => self.limit().await,
        }
    }

    pub async fn target_usage(&self, target: &str) -> Result<(usize, usize), sqlx::Error> {
        let sql = format!(
            "SELECT owner_key,entries FROM {} WHERE target=$1 OR target=$2",
            self.table
        );
        let rows: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(sql.as_str()))
            .bind(target)
            .bind(format!("base:{target}"))
            .fetch_all(&self.pool)
            .await?;
        let missing_base = !rows.iter().any(|(owner, _)| owner == "__base__");
        let (base, user) = sum_target_usage(rows)?;
        if missing_base {
            let defaults = crate::instructions::tool_defaults(target);
            return Ok((crate::budget::used(&defaults.entries), user));
        }
        Ok((base, user))
    }

    pub async fn set_target_limit(&self, target: &str, value: usize) -> Result<(), sqlx::Error> {
        if !crate::budget::valid_limit(value) {
            return Err(sqlx::Error::Decode("invalid target limit".into()));
        }
        let (base, user) = self.target_usage(target).await?;
        if base + user > value {
            return Err(sqlx::Error::Decode(
                "limit below existing target usage".into(),
            ));
        }
        let schema = self
            .table
            .strip_suffix(".agent_guidance")
            .unwrap_or_default();
        sqlx::query("INSERT INTO public.agent_guidance_target_limits(schema_name,target,max_chars) VALUES($1,$2,$3) ON CONFLICT(schema_name,target) DO UPDATE SET max_chars=EXCLUDED.max_chars")
            .bind(schema).bind(target).bind(value as i32).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn set_limit(&self, value: usize) -> Result<(), sqlx::Error> {
        if !crate::budget::valid_limit(value) {
            return Err(sqlx::Error::Decode(
                "invalid guidance character limit".into(),
            ));
        }
        sqlx::query(
            "UPDATE public.agent_guidance_configuration SET default_chars=$1 WHERE id=TRUE",
        )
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
        let mut result = decode_guidance(rows)?;
        if owner == "__base__" {
            Self::fill_defaults(&mut result, targets);
        }
        Ok(result)
    }

    fn fill_defaults(result: &mut BTreeMap<String, Snapshot>, targets: &[String]) {
        for target in targets {
            if let Some(key) = target.strip_prefix("base:tool:") {
                result
                    .entry(target.clone())
                    .or_insert_with(|| crate::instructions::tool_defaults(&format!("tool:{key}")));
            }
        }
    }

    pub async fn saved_targets(
        &self,
        owner: &str,
    ) -> Result<BTreeMap<String, Snapshot>, sqlx::Error> {
        let sql = format!(
            "SELECT target,entries FROM {} WHERE owner_key=$1",
            self.table
        );
        let rows = sqlx::query_as(AssertSqlSafe(sql.as_str()))
            .bind(owner)
            .fetch_all(&self.pool)
            .await?;
        decode_guidance(rows)
    }

    pub async fn delete_saved(&self, owner: &str, target: &str) -> Result<bool, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let sql = format!(
            "DELETE FROM {} WHERE owner_key=$1 AND target=$2",
            self.table
        );
        let deleted = sqlx::query(AssertSqlSafe(sql.as_str()))
            .bind(owner)
            .bind(target)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
        if deleted {
            self.persist_audit(&mut tx, owner, target, 0).await?;
        }
        tx.commit().await?;
        Ok(deleted)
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
