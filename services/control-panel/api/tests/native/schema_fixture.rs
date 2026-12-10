//! Disposable-only reconstruction of the exact 0007 Panel audit DDL.
//! Production code never recreates either retired table.
use briareus_control_panel_api::database::Database;

pub(crate) async fn restore_retired_tables(db: &Database) {
    match db {
        Database::Postgres(pool) => {
            for ddl in retired_schema_statements(true) {
                sqlx::raw_sql(ddl).execute(pool).await.unwrap();
            }
        }
        Database::Sqlite(pool) => {
            for ddl in retired_schema_statements(false) {
                sqlx::raw_sql(ddl).execute(pool).await.unwrap();
            }
        }
    }
}

fn retired_schema_statements(postgres: bool) -> Vec<&'static str> {
    let source = if postgres {
        include_str!("../../migrations/postgresql/0001_initial.sql")
    } else {
        include_str!("../../migrations/sqlite/0001_initial.sql")
    };
    let statements: Vec<_> = source
        .split(';')
        .map(str::trim)
        .filter(|statement| {
            statement.starts_with("CREATE TABLE invocations (")
                || statement.starts_with("CREATE TABLE management_config (")
                || statement.starts_with("CREATE INDEX ix_invocations_")
        })
        .collect();
    assert_eq!(
        statements.len(),
        9,
        "fixture must use the exact historical table/index DDL"
    );
    statements
}
