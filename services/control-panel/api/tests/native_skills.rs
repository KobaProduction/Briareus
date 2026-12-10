#[path = "native/schema_fixture.rs"]
mod schema_fixture;
#[path = "native/skills_contract.rs"]
mod skills_contract;
use briareus_control_panel_api::database::{Database, DatabaseSettings};
use briareus_skills_registry::database::{
    Database as SkillsDatabase, DatabaseSettings as SkillsSettings,
};
#[tokio::test]
async fn sqlite_skills_registry() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(dir.path().join("legacy.sqlite")))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    schema_fixture::restore_compat_tables(&db).await;
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    let legacy = SkillsDatabase::Sqlite(pool.clone());
    skills_contract::exercise(legacy.clone()).await;
    let target = SkillsDatabase::connect(SkillsSettings::Sqlite(dir.path().join("skills.sqlite")))
        .await
        .unwrap();
    skills_contract::migration(legacy, target.clone()).await;
    skills_contract::delegated(target.clone()).await;
    target.close().await;
    db.close().await;
}

#[tokio::test]
async fn corrupt_legacy_copy_rolls_back_destination() {
    use briareus_skills_registry::{DraftEdit, SkillError, SkillStore, SourceKind, SourceSpec};
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(
        dir.path().join("legacy-corrupt.sqlite"),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    schema_fixture::restore_compat_tables(&db).await;
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    let legacy = SkillsDatabase::Sqlite(pool.clone());
    let store = SkillStore::new(legacy.clone());
    store
        .create(SourceSpec {
            id: "fixture".into(),
            kind: SourceKind::Local,
            repository: String::new(),
            marketplace_root: String::new(),
        })
        .await
        .unwrap();
    store
        .stage_edit(
            "fixture",
            0,
            None,
            DraftEdit::CreateSkill {
                package: "local".into(),
                name: "demo".into(),
                description: "Fixture".into(),
                body: "Original".into(),
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE skill_revisions SET snapshot_json='{}'")
        .execute(pool)
        .await
        .unwrap();
    let target = SkillsDatabase::connect(SkillsSettings::Sqlite(dir.path().join("target.sqlite")))
        .await
        .unwrap();
    assert_eq!(
        SkillStore::copy_legacy(&legacy, &target).await,
        Err(SkillError::Integrity)
    );
    assert!(target.require_ready().await.is_err());
    let SkillsDatabase::Sqlite(p) = &target else {
        unreachable!()
    };
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type='table'")
        .fetch_one(p)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let unchanged: String = sqlx::query_scalar("SELECT snapshot_json FROM skill_revisions")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(unchanged, "{}");
    target.close().await;
    db.close().await;
}
