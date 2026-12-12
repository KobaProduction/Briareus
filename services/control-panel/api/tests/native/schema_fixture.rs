//! Disposable-only reconstruction of former Control Panel tables.
//! Production migrations never use these fixtures.
use super::Database;

pub(crate) async fn restore_compat_tables(db: &Database) {
    let pg = matches!(db, Database::Postgres(_));
    let source = if pg {
        include_str!("../../migrations/postgresql/0001_initial.sql")
    } else {
        include_str!("../../migrations/sqlite/0001_initial.sql")
    };
    let mut statements = split(source)
        .into_iter()
        .filter(|s| {
            if let Some(name) = s.strip_prefix("CREATE TABLE ") {
                let name = name.split_whitespace().next().unwrap_or("");
                return is_legacy(name);
            }
            s.starts_with("CREATE UNIQUE INDEX ix_") && s.contains("_accounts_alias")
                || s.starts_with("CREATE INDEX ix_") && s.contains("_accounts_enabled")
                || s.starts_with("INSERT INTO grafana_runtime_settings")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        statements.len(),
        21,
        "historical Panel account/policy SQL must remain exact"
    );
    for path in [
        include_str!("../../migrations/0004_git_commit_identity.sql"),
        include_str!("../../migrations/0005_account_commit_identity.sql"),
    ] {
        statements.extend(
            split(path)
                .into_iter()
                .filter(|s| s.starts_with("ALTER TABLE ")),
        );
    }
    statements.extend(split(include_str!(
        "../../migrations/0006_skills_registry.sql"
    )));
    statements.extend(split(include_str!(
        "../../migrations/0007_signoz_alert_policy.sql"
    )));
    match db {
        Database::Postgres(pool) => {
            for sql in &statements {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
                    .execute(pool)
                    .await
                    .unwrap();
            }
        }
        Database::Sqlite(pool) => {
            for sql in &statements {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
                    .execute(pool)
                    .await
                    .unwrap();
            }
        }
    }
}

// Disposable owner-schema admission fixture. Uses the real owner DDL, but
// synthetic identifiers and credentials; no production database is reached.
#[allow(dead_code)]
pub(crate) async fn seed_owner_account_coverage(db: &Database) {
    let Database::Postgres(pool) = db else { return };
    for (legacy, owner) in [
        ("github_accounts", "github_hand"),
        ("gitlab_accounts", "gitlab_hand"),
        ("coolify_accounts", "coolify_hand"),
        ("grafana_accounts", "grafana_hand"),
        ("signoz_accounts", "signoz_hand"),
    ] {
        let sql = format!("SELECT id FROM public.{legacy}");
        let ids: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
            .fetch_all(pool)
            .await
            .unwrap();
        if ids.is_empty() {
            continue;
        }
        let mut tx = pool.begin().await.unwrap();
        let init = format!("CREATE SCHEMA IF NOT EXISTS {owner}; SET LOCAL search_path TO {owner}");
        sqlx::raw_sql(sqlx::AssertSqlSafe(init.as_str()))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!(
            "../../../../../shared/provider-accounts/src/schema_postgres.sql"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("UPDATE account_ownership_state SET active=TRUE,generation=1 WHERE id=1")
            .execute(&mut *tx)
            .await
            .unwrap();
        for id in ids {
            sqlx::query("INSERT INTO owner_accounts(id,alias,revision,enabled,public_json,encrypted_credential) VALUES($1,$2,1,TRUE,'{}','synthetic-fixture') ON CONFLICT(id) DO NOTHING")
                .bind(&id).bind(&id).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
}

fn is_legacy(name: &str) -> bool {
    matches!(
        name,
        "browser_runtime_settings"
            | "coolify_accounts"
            | "github_accounts"
            | "github_runtime_settings"
            | "gitlab_accounts"
            | "gitlab_runtime_settings"
            | "grafana_accounts"
            | "grafana_runtime_settings"
            | "runtime_settings"
            | "signoz_accounts"
    )
}

fn split(source: &str) -> Vec<String> {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n")
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

// The same read-only fixture source is compiled into test binaries with
// different migration coverage. Audit DDL is needed only by downgrade suites.
#[allow(dead_code)]
pub(crate) async fn restore_retired_tables(db: &Database) {
    let compat_exists: bool = match db {
        Database::Postgres(pool) => {
            sqlx::query_scalar("SELECT to_regclass('public.browser_runtime_settings') IS NOT NULL")
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Database::Sqlite(pool) => sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='browser_runtime_settings')",
        )
        .fetch_one(pool)
        .await
        .unwrap(),
    };
    if !compat_exists {
        restore_compat_tables(db).await;
    }
    let source = if matches!(db, Database::Postgres(_)) {
        include_str!("../../migrations/postgresql/0001_initial.sql")
    } else {
        include_str!("../../migrations/sqlite/0001_initial.sql")
    };
    let statements = split(source)
        .into_iter()
        .filter(|s| {
            s.starts_with("CREATE TABLE invocations (")
                || s.starts_with("CREATE TABLE management_config (")
                || s.starts_with("CREATE INDEX ix_invocations_")
        })
        .collect::<Vec<_>>();
    assert_eq!(statements.len(), 9, "historical audit DDL drift");
    match db {
        Database::Postgres(pool) => {
            for ddl in statements {
                sqlx::raw_sql(sqlx::AssertSqlSafe(ddl.as_str()))
                    .execute(pool)
                    .await
                    .unwrap();
            }
        }
        Database::Sqlite(pool) => {
            for ddl in statements {
                sqlx::raw_sql(sqlx::AssertSqlSafe(ddl.as_str()))
                    .execute(pool)
                    .await
                    .unwrap();
            }
        }
    }
}
