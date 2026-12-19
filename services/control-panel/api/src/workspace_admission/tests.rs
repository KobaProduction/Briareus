use std::path::Path;

use crate::database::{Database, DatabaseSettings};
use tokio::task::JoinSet;

use super::*;

async fn storage(path: &Path) -> Database {
    let db = Database::connect(DatabaseSettings::Sqlite(path.to_path_buf()))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    db
}

async fn open_store(path: &Path) -> WorkspaceStore {
    let db = storage(path).await;
    WorkspaceStore::new(db.open_workspace_admission().await.unwrap())
}

async fn set_ten(store: &WorkspaceStore) {
    let (counts, changed) = store.set_capacity("node-a", 10, 2).await.unwrap();
    assert!(changed);
    assert_eq!(counts.desired_count, 10);
}

async fn reserve_ten(store: &WorkspaceStore) -> Vec<Uuid> {
    let mut tasks = JoinSet::new();
    for _ in 0..10 {
        let store = store.clone();
        tasks.spawn(async move {
            let id = Uuid::new_v4();
            assert!(store.reserve("node-a", id).await.unwrap().1);
            id
        });
    }
    let mut ids = Vec::new();
    while let Some(done) = tasks.join_next().await {
        ids.push(done.unwrap());
    }
    assert_eq!(ids.iter().copied().collect::<BTreeSet<_>>().len(), 10);
    ids
}

async fn assert_full_without_eviction(store: &WorkspaceStore) {
    assert_eq!(
        store.reserve("node-a", Uuid::new_v4()).await,
        Err(WorkspaceError::Full)
    );
    assert_eq!(
        store.set_capacity("node-a", 9, 10).await,
        Err(WorkspaceError::Occupied)
    );
    let counts = store.counts("node-a").await.unwrap();
    assert_eq!((counts.desired_count, counts.active_count), (10, 10));
}

#[tokio::test]
async fn workspace_admission_survives_restart_without_eviction() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("workspace.sqlite");
    let db = storage(&path).await;
    let owner = db.open_workspace_admission().await.unwrap();
    let store = WorkspaceStore::new(owner.clone());
    assert_eq!(store.counts("node-a").await.unwrap().desired_count, 2);
    set_ten(&store).await;
    let ids = reserve_ten(&store).await;
    assert_full_without_eviction(&store).await;
    owner.0.close().await;
    db.close().await;

    let restarted = open_store(&path).await;
    assert_shrink_after_release(&restarted, ids[0]).await;
}

async fn assert_shrink_after_release(store: &WorkspaceStore, id: Uuid) {
    assert_full_without_eviction(store).await;
    assert_existing_lease_can_be_recovered(store, id).await;
    let next = store.release("node-a", id).await.unwrap();
    assert_eq!(next.active_count, 9);
    let (next, changed) = store.set_capacity("node-a", 9, 10).await.unwrap();
    assert!(changed);
    assert_eq!((next.desired_count, next.active_count), (9, 9));
}

async fn assert_existing_lease_can_be_recovered(store: &WorkspaceStore, id: Uuid) {
    let (counts, created) = store.reserve("node-a", id).await.unwrap();
    assert!(!created);
    assert_eq!(counts.active_count, 10);
}

#[tokio::test]
async fn workspace_admission_is_node_scoped_and_compare_and_set() {
    let root = tempfile::tempdir().unwrap();
    let store = open_store(&root.path().join("workspace.sqlite")).await;
    set_ten(&store).await;
    let id = Uuid::new_v4();
    store.reserve("node-a", id).await.unwrap();
    assert_eq!(store.counts("node-b").await.unwrap().desired_count, 2);
    assert_eq!(
        store.release("node-b", id).await,
        Err(WorkspaceError::Unknown)
    );
    assert_capacity_compare_and_set(&store).await;
    assert_eq!(store.counts("node-a").await.unwrap().active_count, 1);
}

async fn assert_capacity_compare_and_set(store: &WorkspaceStore) {
    assert_eq!(
        store.set_capacity("node-a", 8, 2).await,
        Err(WorkspaceError::Stale)
    );
    assert!(!store.set_capacity("node-a", 10, 2).await.unwrap().1);
    assert_eq!(
        store.set_capacity("node-a", 11, 10).await,
        Err(WorkspaceError::Invalid)
    );
}

#[tokio::test]
async fn workspace_admission_keeps_legacy_core_guard_and_restart_compatible() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("panel.sqlite");
    let core = storage(&path).await;
    let owner = core.open_workspace_admission().await.unwrap();
    let store = WorkspaceStore::new(owner.clone());
    set_ten(&store).await;
    let id = Uuid::new_v4();
    store.reserve("node-a", id).await.unwrap();
    owner.0.close().await;
    core.close().await;

    let old_core = storage(&path).await;
    assert_core_tables_unchanged(&old_core).await;
    let restarted = open_store(&path).await;
    let (counts, created) = restarted.reserve("node-a", id).await.unwrap();
    assert!(!created);
    assert_eq!((counts.desired_count, counts.active_count), (10, 1));
}

async fn assert_core_tables_unchanged(core: &Database) {
    let Database::Sqlite(pool) = core else {
        unreachable!("this fixture owns only SQLite");
    };
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(tables, ["cached_snapshots", "control_panel_schema"]);
    assert_eq!(crate::migrations::HEAD, "0009_retire_panel_compat");
}

#[tokio::test]
async fn workspace_admission_memory_fixture_keeps_separate_catalog() {
    let core = storage(Path::new(":memory:")).await;
    let owner = core.open_workspace_admission().await.unwrap();
    let store = WorkspaceStore::new(owner);
    set_ten(&store).await;
    assert_core_tables_unchanged(&core).await;
    core.migrate().await.unwrap();
}

#[test]
fn workspace_admission_rejects_nonempty_or_corrupt_persistence() {
    let id = Uuid::new_v4();
    let bad = [
        r#"{"desired_count":0,"leases":[]}"#.to_owned(),
        format!(r#"{{"desired_count":2,"leases":["{id}","{id}"]}}"#),
        format!(
            r#"{{"desired_count":1,"leases":["{id}","00000000-0000-4000-8000-000000000001"]}}"#
        ),
        r#"{"desired_count":2,"leases":[],"project_path":"/projects/anything"}"#.to_owned(),
    ];
    for payload in bad {
        assert_eq!(Pool::read(&payload), Err(WorkspaceError::Unavailable));
    }
}
