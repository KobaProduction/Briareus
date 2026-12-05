#[path = "native/snapshot_contract.rs"]
mod snapshot_contract;

use briareus_control_panel_api::database::{Database, DatabaseSettings};

#[tokio::test]
async fn sqlite_snapshot_refresh_contract() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    snapshot_contract::exercise(db.clone()).await;
    db.close().await;
}
