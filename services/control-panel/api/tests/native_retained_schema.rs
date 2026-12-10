//! Migration safety: retain historical rows until the coordinated DB cutover.
use briareus_control_panel_api::database::{Database, DatabaseSettings};

#[tokio::test]
async fn retired_invocations_survive_current_schema_validation() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(dir.path().join("test.sqlite3")))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    let Database::Sqlite(pool) = &db else {
        panic!("disposable SQLite expected")
    };
    sqlx::query("INSERT INTO invocations (id,request_id,module,tool,account_id,provider,status,duration_ms,error_type,arguments_json,result_json,error_message,occurred_at) VALUES ('historic-id','fixture','github','get_commit','','github','success',10.0,'','','','','2026-01-01 00:00:00')")
        .execute(pool).await.unwrap();
    db.migrate().await.unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM invocations WHERE id='historic-id' AND tool='get_commit'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        count, 1,
        "schema validation must not delete historical audit"
    );
    db.close().await;
}
