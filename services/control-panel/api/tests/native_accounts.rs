#[path = "native/accounts_contract.rs"]
mod accounts_contract;
#[path = "native/schema_fixture.rs"]
mod schema_fixture;

use briareus_control_panel_api::database::{Database, DatabaseSettings};

#[tokio::test]
async fn sqlite_accounts_contract() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(dir.path().join("test.sqlite3")))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    schema_fixture::restore_compat_tables(&db).await;
    accounts_contract::exercise(db.clone()).await;
    db.close().await;
}
