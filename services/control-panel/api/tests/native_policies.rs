#[path = "native/policy_contract.rs"]
mod policy_contract;
#[path = "native/schema_fixture.rs"]
mod schema_fixture;
use briareus_control_panel_api::database::{Database, DatabaseSettings};
#[tokio::test]
async fn sqlite_runtime_policy_contract() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(dir.path().join("test.sqlite3")))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    schema_fixture::restore_compat_tables(&db).await;
    policy_contract::exercise(db.clone()).await;
    db.close().await;
}
