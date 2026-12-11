#[path = "native/skills_contract.rs"]
mod skills_contract;
use briareus_skills_registry::database::{Database, DatabaseSettings};

#[tokio::test]
async fn sqlite_skills_current_github_catalog() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    db.initialize_empty().await.unwrap();
    db.prepare_webhooks().await.unwrap();
    skills_contract::exercise(db.clone()).await;
    db.close().await;
}
