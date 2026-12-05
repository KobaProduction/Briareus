#[path = "native/audit_contract.rs"]
mod audit_contract;
use briareus_control_panel_api::database::{Database, DatabaseSettings};
#[tokio::test]
async fn sqlite_audit_contract() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(dir.path().join("test.sqlite3")))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    audit_contract::exercise(db.clone()).await;
    db.close().await;
}
