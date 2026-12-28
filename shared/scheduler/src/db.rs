use crate::{Job, Run};
use anyhow::{Result, ensure};
use sqlx::{
    PgPool, Postgres, Transaction,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{env, time::Duration};

pub(crate) type Tx<'a> = Transaction<'a, Postgres>;
const CLOCK: &str = "SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint";

pub(crate) async fn pool(owner: &str, password: String) -> Result<PgPool> {
    let options = PgConnectOptions::new_without_pgpass()
        .host(&env::var("POSTGRES_HOST").unwrap_or_else(|_| "postgres".into()))
        .port(
            env::var("POSTGRES_PORT")
                .unwrap_or_else(|_| "5432".into())
                .parse()?,
        )
        .database(&env::var("POSTGRES_DATABASE").unwrap_or_else(|_| "briareus".into()))
        .username(&env::var("POSTGRES_USERNAME").unwrap_or_else(|_| "postgres".into()))
        .password(&password);
    connect(owner, options).await
}

pub(crate) async fn connect(owner: &str, options: PgConnectOptions) -> Result<PgPool> {
    let schema = match owner {
        "playwright" => "playwright_hand",
        "serena" => "serena",
        "ghidra" => "ghidra",
        _ => anyhow::bail!("unknown owner"),
    };
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .acquire_timeout(Duration::from_secs(4))
        .connect_with(options.options([
            ("search_path", schema),
            ("lock_timeout", "3000"),
            ("statement_timeout", "5000"),
        ]))
        .await?;
    migrate(&pool, owner, schema).await?;
    Ok(pool)
}
async fn migrate(pool: &PgPool, owner: &str, schema: &str) -> Result<()> {
    let (mut tx, _) = begin(pool, owner).await?;
    let ddl = format!("CREATE SCHEMA IF NOT EXISTS {schema}");
    sqlx::query(sqlx::AssertSqlSafe(ddl.as_str()))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("schema.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

// Serialize short decisions for this Hand only. No external I/O under the lock.
pub(crate) async fn begin(pool: &PgPool, owner: &str) -> Result<(Tx<'static>, i64)> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(738210,hashtext($1))")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let at = sqlx::query_scalar(CLOCK).fetch_one(&mut *tx).await?;
    Ok((tx, at))
}
pub(crate) async fn get(
    tx: &mut Tx<'_>,
    kind: &str,
    key: &str,
    scope: &str,
) -> Result<Option<Job>> {
    let row: Option<String> = sqlx::query_scalar(
        "SELECT body FROM scheduled_jobs WHERE kind=$1 AND resource_id=$2 AND scope=$3 FOR UPDATE",
    )
    .bind(kind)
    .bind(key)
    .bind(scope)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|s| serde_json::from_str(&s)).transpose()?)
}
pub(crate) async fn save(
    tx: &mut Tx<'_>,
    mut job: Job,
    at: i64,
    token: Option<&str>,
) -> Result<()> {
    job.updated_at = at;
    sqlx::query("INSERT INTO scheduled_jobs(id,kind,resource_id,revision,status,due,lease_token,body,updated_ms,scope,scope_until)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,CASE WHEN $10='' THEN NULL ELSE $9+90000 END) ON CONFLICT(id) DO UPDATE SET
         revision=$4,status=$5,due=$6,lease_token=$7,body=$8,updated_ms=$9,scope_until=excluded.scope_until")
        .bind(&job.id).bind(&job.kind).bind(&job.resource_id).bind(job.revision)
        .bind(&job.status).bind(job.next()).bind(token).bind(serde_json::to_string(&job)?).bind(at).bind(&job.execution.instance)
        .execute(&mut **tx).await?;
    Ok(())
}
pub(crate) async fn count(tx: &mut Tx<'_>, kind: &str) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM scheduled_jobs WHERE kind=$1 AND due IS NOT NULL")
            .bind(kind)
            .fetch_one(&mut **tx)
            .await?,
    )
}

pub(crate) async fn end_run(
    tx: &mut Tx<'_>,
    token: &str,
    at: i64,
    outcome: &str,
    error: Option<&str>,
) -> Result<()> {
    let result=sqlx::query("UPDATE scheduled_job_runs SET finished_at=$2,outcome=$3,error=$4 WHERE token=$1 AND finished_at IS NULL")
        .bind(token).bind(at).bind(outcome).bind(error).execute(&mut **tx).await?;
    ensure!(result.rows_affected() == 1, "stale run");
    Ok(())
}
type RunRow = (i64, i64, String, Option<String>, i32, i64);
fn run(id: &str, (started_at, finished_at, outcome, error, attempt, scheduled_at): RunRow) -> Run {
    Run {
        job_id: id.into(),
        started_at,
        finished_at,
        outcome,
        error,
        attempt: attempt as u32,
        scheduled_at,
    }
}
pub(crate) async fn history(pool: &PgPool, id: &str) -> Result<Vec<Run>> {
    let rows = sqlx::query_as::<_, RunRow>(
        "SELECT started_at,finished_at,outcome,error,attempt,scheduled_at FROM scheduled_job_runs
         WHERE job_id=$1 AND finished_at IS NOT NULL ORDER BY started_at DESC,token DESC LIMIT 100",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| run(id, row)).collect())
}
