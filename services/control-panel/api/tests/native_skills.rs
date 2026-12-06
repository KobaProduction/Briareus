#[path = "native/skills_contract.rs"]
mod skills_contract;
use briareus_control_panel_api::database::{Database, DatabaseSettings};
#[tokio::test]
async fn sqlite_skills_registry() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(dir.path().join("skills.sqlite")))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    skills_contract::exercise(db.clone()).await;
    db.close().await;
}
