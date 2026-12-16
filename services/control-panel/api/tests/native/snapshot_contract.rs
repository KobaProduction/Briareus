//! Snapshot refresh, stale status and claim-CAS acceptance for both SQLx backends.
use briareus_control_panel_api::{
    database::Database,
    files::Files,
    snapshots::{OVERVIEW, Snapshots, WORKSPACE},
};
use chrono::{Duration, NaiveDateTime, Utc};
use serde_json::{Value, json};

const SET_SNAPSHOT_TIMES: &str =
    "UPDATE cached_snapshots SET updated_at=$1,attempted_at=$2 WHERE key=$3";

async fn postgres_times(
    pool: &sqlx::PgPool,
    key: &str,
    updated: NaiveDateTime,
    attempted: NaiveDateTime,
) {
    sqlx::query(SET_SNAPSHOT_TIMES)
        .bind(updated)
        .bind(attempted)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
}

async fn sqlite_times(
    pool: &sqlx::SqlitePool,
    key: &str,
    updated: NaiveDateTime,
    attempted: NaiveDateTime,
) {
    sqlx::query(SET_SNAPSHOT_TIMES)
        .bind(updated)
        .bind(attempted)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
}

async fn set_times(db: &Database, key: &str, updated: NaiveDateTime, attempted: NaiveDateTime) {
    match db {
        Database::Postgres(pool) => postgres_times(pool, key, updated, attempted).await,
        Database::Sqlite(pool) => sqlite_times(pool, key, updated, attempted).await,
    }
}

async fn seed_ready_overview(snapshots: &Snapshots) -> Value {
    snapshots
        .ensure(OVERVIEW, "reverse_overview", json!({}), 30)
        .await
        .unwrap();
    let overview = json!({"projects":[],"workers":[]});
    assert!(snapshots.claim(OVERVIEW, 20).await.unwrap());
    snapshots.success(OVERVIEW, overview.clone()).await.unwrap();
    assert!(!snapshots.claim(OVERVIEW, 20).await.unwrap());
    overview
}

async fn assert_overview_claim_cas(db: &Database, snapshots: &Snapshots, overview: &Value) {
    // Successful snapshots can refresh before their freshness deadline.
    let old = Utc::now().naive_utc() - Duration::seconds(21);
    set_times(db, OVERVIEW, old, old).await;
    assert_eq!(snapshots.view(OVERVIEW).await.unwrap().1["stale"], false);
    let (a, b) = tokio::join!(snapshots.claim(OVERVIEW, 20), snapshots.claim(OVERVIEW, 20));
    assert_ne!(a.unwrap(), b.unwrap(), "only one claimant can refresh");
    assert!(!snapshots.claim(OVERVIEW, 20).await.unwrap());
    let (payload, meta) = snapshots.view(OVERVIEW).await.unwrap();
    assert_eq!(payload, *overview);
    assert_eq!(meta["status"], "refreshing");
    assert_eq!(meta["stale"], false);
}

async fn assert_failed_snapshot_backoff(db: &Database, snapshots: &Snapshots, overview: &Value) {
    snapshots.error(OVERVIEW).await.unwrap();
    assert!(!snapshots.claim(OVERVIEW, 20).await.unwrap());
    let retry = Utc::now().naive_utc() - Duration::seconds(61);
    let expired = Utc::now().naive_utc() - Duration::seconds(31);
    set_times(db, OVERVIEW, expired, retry).await;
    let (payload, meta) = snapshots.view(OVERVIEW).await.unwrap();
    assert_eq!(payload, *overview);
    assert_eq!(meta["status"], "error");
    assert_eq!(meta["stale"], true);
    assert!(snapshots.claim(OVERVIEW, 20).await.unwrap());
}

async fn assert_successful_recovery(snapshots: &Snapshots, overview: Value) {
    snapshots.success(OVERVIEW, overview).await.unwrap();
    let (_, meta) = snapshots.view(OVERVIEW).await.unwrap();
    assert_eq!(meta["status"], "ready");
    assert_eq!(meta["stale"], false);
    assert_eq!(meta["error_type"], "");
    assert!(!snapshots.claim(OVERVIEW, 20).await.unwrap());
}

async fn assert_workspace_refresh_headroom(db: &Database, snapshots: &Snapshots) {
    // Slow filesystem scans need headroom; do not extend the configured TTL.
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
    set_times(db, WORKSPACE, old, old).await;
    assert_eq!(snapshots.view(WORKSPACE).await.unwrap().1["stale"], false);
    assert!(snapshots.claim(WORKSPACE, 270).await.unwrap());
    assert!(!snapshots.claim(WORKSPACE, 270).await.unwrap());
}

pub async fn exercise(db: Database) {
    let snapshots = Snapshots::new(db.clone());
    let overview = seed_ready_overview(&snapshots).await;
    assert_overview_claim_cas(&db, &snapshots, &overview).await;
    assert_failed_snapshot_backoff(&db, &snapshots, &overview).await;
    assert_successful_recovery(&snapshots, overview).await;
    assert_workspace_refresh_headroom(&db, &snapshots).await;
}
