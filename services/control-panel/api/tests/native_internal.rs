#[path = "native/internal_contract.rs"]
mod internal_contract;
use briareus_control_panel_api::database::{Database, DatabaseSettings};
#[tokio::test]
async fn sqlite_internal_http_contract() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(dir.path().join("test.sqlite3")))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    internal_contract::exercise(db.clone()).await;
    db.close().await;
}
