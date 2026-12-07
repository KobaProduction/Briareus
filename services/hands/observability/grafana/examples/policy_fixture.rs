//! Disposable native SQLite policy fixture for remaining legacy MCP tests.
//! No production tokens, remote databases or browser state. Remove the fixture
//! directory when the caller finishes the tests.
use std::{env, path::PathBuf};

use anyhow::{Context, Result, ensure};
use briareus_grafana_policy::{Policy, categories};
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let path = PathBuf::from(args.next().context("missing disposable fixture path")?);
    let mode = args.next().context("missing fixture mode: all | core")?;
    ensure!(args.next().is_none(), "unexpected arguments");
    ensure!(
        matches!(mode.as_str(), "all" | "core"),
        "unsupported fixture mode"
    );
    ensure!(
        !path.exists() && path.parent().is_some_and(|p| p.is_dir()),
        "fixture must be a new SQLite file under an existing directory"
    );
    let db = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true),
    )
    .await?;
    sqlx::raw_sql("CREATE TABLE schema_version(version INTEGER PRIMARY KEY); INSERT INTO schema_version VALUES(1);")
        .execute(&db).await?;
    sqlx::raw_sql(include_str!("../src/policy_schema_sqlite.sql"))
        .execute(&db)
        .await?;
    let mut policy = Policy::core_read_only();
    if mode == "all" {
        policy.enabled_categories = categories().iter().map(|s| s.to_string()).collect();
        policy.writes_enabled = true;
    }
    let policy = policy.normalized().map_err(|s| anyhow::anyhow!(s))?;
    sqlx::query("INSERT INTO tool_policy(id,revision,policy_json) VALUES(1,?1,?2)")
        .bind(policy.revision)
        .bind(serde_json::to_string(&policy)?)
        .execute(&db)
        .await?;
    db.close().await;
    Ok(())
}
