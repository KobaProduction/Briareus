use briareus_control_panel_api::{
    database::Database,
    files::Files,
    snapshots::{OVERVIEW, Snapshots, WORKSPACE},
};
use chrono::{Duration, NaiveDateTime, Utc};
use serde_json::json;

async fn set_times(db: &Database, key: &str, updated: NaiveDateTime, attempted: NaiveDateTime) {
    let q = "UPDATE cached_snapshots SET updated_at=$1,attempted_at=$2 WHERE key=$3";
    match db {
        Database::Postgres(p) => sqlx::query(q)
            .bind(updated)
            .bind(attempted)
            .bind(key)
            .execute(p)
            .await
            .unwrap()
            .rows_affected(),
        Database::Sqlite(p) => sqlx::query(q)
            .bind(updated)
            .bind(attempted)
            .bind(key)
            .execute(p)
            .await
            .unwrap()
            .rows_affected(),
    };
}

pub async fn exercise(db: Database) {
    let snapshots = Snapshots::new(db.clone());
    snapshots
        .ensure(OVERVIEW, "reverse_overview", json!({}), 30)
        .await
        .unwrap();
    let overview = json!({"projects":[],"workers":[]});
    assert!(snapshots.claim(OVERVIEW, 20).await.unwrap());
    snapshots.success(OVERVIEW, overview.clone()).await.unwrap();
    assert!(!snapshots.claim(OVERVIEW, 20).await.unwrap());

    // A successful snapshot must be refreshable before its freshness deadline.
    let old = Utc::now().naive_utc() - Duration::seconds(21);
    set_times(&db, OVERVIEW, old, old).await;
    assert_eq!(snapshots.view(OVERVIEW).await.unwrap().1["stale"], false);
    let (a, b) = tokio::join!(snapshots.claim(OVERVIEW, 20), snapshots.claim(OVERVIEW, 20));
    assert_ne!(a.unwrap(), b.unwrap(), "only one claimant can refresh");
    assert!(!snapshots.claim(OVERVIEW, 20).await.unwrap());
    let (payload, meta) = snapshots.view(OVERVIEW).await.unwrap();
    assert_eq!(payload, overview);
    assert_eq!(meta["status"], "refreshing");
    assert_eq!(meta["stale"], false);

    // Keep stale-state reporting truthful and back off real failures.
    snapshots.error(OVERVIEW).await.unwrap();
    assert!(!snapshots.claim(OVERVIEW, 20).await.unwrap());
    let retry = Utc::now().naive_utc() - Duration::seconds(61);
    let expired = Utc::now().naive_utc() - Duration::seconds(31);
    set_times(&db, OVERVIEW, expired, retry).await;
    let (payload, meta) = snapshots.view(OVERVIEW).await.unwrap();
    assert_eq!(payload, overview);
    assert_eq!(meta["status"], "error");
    assert_eq!(meta["stale"], true);
    assert!(snapshots.claim(OVERVIEW, 20).await.unwrap());
    snapshots.success(OVERVIEW, overview).await.unwrap();
    let (_, meta) = snapshots.view(OVERVIEW).await.unwrap();
    assert_eq!(meta["status"], "ready");
    assert_eq!(meta["stale"], false);
    assert_eq!(meta["error_type"], "");
    assert!(!snapshots.claim(OVERVIEW, 20).await.unwrap());

    // Slow filesystem scans need headroom as well; do not extend the TTL.
    let root = tempfile::tempdir().unwrap();
    let files = Files::new(root.path().to_path_buf(), 1024).unwrap();
    let payload = files.stats().unwrap();
    snapshots
        .ensure(WORKSPACE, "workspace_stats", json!({}), 300)
        .await
        .unwrap();
    assert!(snapshots.claim(WORKSPACE, 270).await.unwrap());
    snapshots.success(WORKSPACE, payload).await.unwrap();
    let old = Utc::now().naive_utc() - Duration::seconds(271);
    set_times(&db, WORKSPACE, old, old).await;
    assert_eq!(snapshots.view(WORKSPACE).await.unwrap().1["stale"], false);
    assert!(snapshots.claim(WORKSPACE, 270).await.unwrap());
    assert!(!snapshots.claim(WORKSPACE, 270).await.unwrap());
}
