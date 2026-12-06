use briareus_control_panel_api::{
    audit::{Audit, Event, Filter, Status},
    crypto::CredentialCipher,
    database::Database,
    policies::{AuditPolicy, Policies},
};
use serde_json::json;

fn event(tool: &str, status: Status) -> Event {
    serde_json::from_value(json!({"request_id":"fixture-request","module":"fixture","tool":tool,"status":status,"duration_ms":12.5,"provider":"github","arguments_json":"{\"nested\":{\"access_token\":\"fixture-secret\"},\"value\":42}","result_json":"{\"password\":\"another-secret\"}","error_message":"Authorization: Bearer hidden-value"})).unwrap()
}

pub async fn exercise(db: Database) {
    let policies = Policies::new(
        db.clone(),
        CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap(),
    );
    // Other shared contracts may have configured policy on the same fixture.
    policies.set_audit(AuditPolicy::default()).await.unwrap();
    let audit = Audit::new(db.clone(), policies.clone());
    let saved = audit
        .record_many(vec![
            event("one", Status::Success),
            event("two", Status::Error),
            event("three", Status::Success),
        ])
        .await
        .unwrap();
    assert_eq!(saved.len(), 3);
    let json = serde_json::to_string(&saved).unwrap();
    for secret in ["fixture-secret", "another-secret", "hidden-value"] {
        assert!(!json.contains(secret));
    }
    let first = audit
        .query(Filter {
            limit: 2,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(first.total, 3);
    assert_eq!(first.count, 2);
    assert!(first.has_more);
    let second = audit
        .query(Filter {
            limit: 2,
            cursor: Some((
                first.next_cursor_at.unwrap().naive_utc(),
                first.next_cursor_id,
            )),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(second.total, 3);
    assert_eq!(second.count, 1);
    assert!(!second.has_more);
    assert!(first.events.iter().all(|v| v.id != second.events[0].id));
    let filtered = audit
        .query(Filter {
            status: Some(Status::Error),
            search: "TWO".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(filtered.count, 1);
    assert_eq!(filtered.events[0].event.tool, "two");
    let summary = audit.summary().await.unwrap();
    assert_eq!(summary.total, 3);
    assert_eq!(summary.errors, 1);
    assert_eq!(summary.error_rate, 33.3);
    assert_eq!(summary.average_duration_ms, 12.5);
    policies
        .set_audit(AuditPolicy {
            logging_capture_payloads: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let added = audit
        .record_many(vec![event("four", Status::Success)])
        .await
        .unwrap();
    assert!(added[0].event.arguments_json.is_empty());
    assert!(added[0].event.error_message.is_empty());
    policies
        .set_audit(AuditPolicy {
            logging_enabled: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        audit
            .record_many(vec![event("not-written", Status::Success)])
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(audit.summary().await.unwrap().total, 4);
    assert!(audit.delete(&added[0].id).await.unwrap());
    assert!(!audit.delete(&added[0].id).await.unwrap());
    assert_eq!(audit.clear().await.unwrap(), 3);
    assert_eq!(audit.summary().await.unwrap().total, 0);
    policies
        .set_audit(AuditPolicy {
            logging_max_records: 100,
            logging_retention_days: 7,
            ..Default::default()
        })
        .await
        .unwrap();
    let records = audit
        .record_many(
            (0..108)
                .map(|_| event("retention", Status::Success))
                .collect(),
        )
        .await
        .unwrap();
    // Age three existing records, preserving the remaining insertion order.
    let old = chrono::Utc::now().naive_utc() - chrono::Duration::days(8);
    for record in records.iter().take(3) {
        match &db {
            Database::Postgres(p) => {
                sqlx::query("UPDATE invocations SET occurred_at=$1 WHERE id=$2")
                    .bind(old)
                    .bind(&record.id)
                    .execute(p)
                    .await
                    .unwrap();
            }
            Database::Sqlite(p) => {
                sqlx::query("UPDATE invocations SET occurred_at=$1 WHERE id=$2")
                    .bind(old)
                    .bind(&record.id)
                    .execute(p)
                    .await
                    .unwrap();
            }
        }
    }
    assert_eq!(audit.cleanup().await.unwrap(), 8);
    assert_eq!(audit.cleanup().await.unwrap(), 0);
    assert_eq!(audit.summary().await.unwrap().total, 100);
    assert!(audit.record_many(vec![]).await.is_err());
    let mut invalid = event("invalid", Status::Error);
    invalid.duration_ms = -1.0;
    assert!(
        audit
            .record_many(vec![event("valid", Status::Success), invalid])
            .await
            .is_err()
    );
    assert_eq!(audit.summary().await.unwrap().total, 100);
    audit.clear().await.unwrap();

    // Simulate the former native head on a disposable DB, including an old
    // Analyzer-R row and a distinct Analyzer-G row. Exercise both SQL dialects.
    let mut r = event("list_decompilers", Status::Success);
    r.module = "analysis".into();
    let mut g = event("list_projects", Status::Success);
    g.module = "analysis-g".into();
    let saved = audit.record_many(vec![r, g]).await.unwrap();
    assert_eq!(saved[0].event.module, "analysis-r");
    assert_eq!(saved[1].event.module, "analysis-g");
    macro_rules! previous_head {
        ($pool:expr) => {{
            sqlx::query("UPDATE invocations SET module='analysis' WHERE id=$1")
                .bind(&saved[0].id)
                .execute($pool)
                .await
                .unwrap();
            sqlx::raw_sql("DROP TABLE signoz_runtime_settings; DROP TABLE skill_revisions; DROP TABLE skill_sources;")
                .execute($pool)
                .await
                .unwrap();
            // Recreate the exact historical schema, not merely its marker.
            for sql in [
                "ALTER TABLE github_accounts DROP COLUMN commit_name",
                "ALTER TABLE github_accounts DROP COLUMN commit_email",
                "ALTER TABLE gitlab_accounts DROP COLUMN commit_name",
                "ALTER TABLE gitlab_accounts DROP COLUMN commit_email",
                "ALTER TABLE github_runtime_settings DROP COLUMN commit_name",
                "ALTER TABLE github_runtime_settings DROP COLUMN commit_email",
                "ALTER TABLE gitlab_runtime_settings DROP COLUMN commit_name",
                "ALTER TABLE gitlab_runtime_settings DROP COLUMN commit_email",
            ] {
                sqlx::query(sql).execute($pool).await.unwrap();
            }
            sqlx::query("UPDATE control_panel_schema SET version='0002_remove_mcp_timeout'")
                .execute($pool)
                .await
                .unwrap();
        }};
    }
    match &db {
        Database::Postgres(pool) => previous_head!(pool),
        Database::Sqlite(pool) => previous_head!(pool),
    }
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let r = audit
        .query(Filter {
            module: "analysis-r".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let g = audit
        .query(Filter {
            module: "analysis-g".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let old = audit
        .query(Filter {
            module: "analysis".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(r.count, 1);
    assert_eq!(g.count, 1);
    assert_eq!(old.count, 0);
    assert_eq!(
        serde_json::to_value(&r.events[0]).unwrap(),
        serde_json::to_value(&saved[0]).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&g.events[0]).unwrap(),
        serde_json::to_value(&saved[1]).unwrap()
    );
    audit.clear().await.unwrap();
}
