use briareus_control_panel_api::{crypto::CredentialCipher, database::Database, policies::*};
pub async fn exercise(db: Database) {
    let store = Policies::new(
        db.clone(),
        CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap(),
    );
    let initial_signoz = store.signoz().await.unwrap();
    assert!(initial_signoz.grants.is_empty());
    let grant = SignozGrant {
        account_id: "fixture-signoz".into(),
        account_revision: "fixture-revision".into(),
        test_notifications_enabled: false,
    };
    let allowed = store
        .set_signoz(SignozPolicy {
            grants: vec![grant.clone()],
            revision: initial_signoz.revision,
        })
        .await
        .unwrap();
    assert_eq!(store.signoz().await.unwrap(), allowed);
    assert!(store.set_signoz(initial_signoz.clone()).await.is_err());
    let revoked = store
        .set_signoz(SignozPolicy {
            grants: vec![],
            revision: allowed.revision,
        })
        .await
        .unwrap();
    assert!(revoked.grants.is_empty());
    // An actual exact prior-head migration, including both existing skills tables.
    match &db {
        Database::Postgres(pool) => {
            sqlx::raw_sql("DROP TABLE signoz_runtime_settings; UPDATE control_panel_schema SET version='0006_skills_registry';").execute(pool).await.unwrap();
        }
        Database::Sqlite(pool) => {
            sqlx::raw_sql("DROP TABLE signoz_runtime_settings; UPDATE control_panel_schema SET version='0006_skills_registry';").execute(pool).await.unwrap();
        }
    }
    db.migrate().await.unwrap();
    assert_eq!(store.signoz().await.unwrap(), initial_signoz);
    assert_eq!(store.terminal().await.unwrap(), TerminalPolicy::default());
    let custom = TerminalPolicy {
        max_concurrent_processes: 7,
        max_exec_timeout_seconds: 300,
        max_job_runtime_seconds: 3600,
    };
    store.set_terminal(custom.clone()).await.unwrap();
    // A configured pair is data, not a legacy sentinel: no silent overwrite.
    assert_eq!(store.terminal().await.unwrap(), custom);
    assert!(
        store
            .set_terminal(TerminalPolicy {
                max_concurrent_processes: 0,
                ..custom
            })
            .await
            .is_err()
    );
    assert_eq!(
        store.git(GitProvider::Github).await.unwrap(),
        GitPolicy::default()
    );
    let policy = GitPolicy {
        remote_source_mutations_enabled: true,
        ..Default::default()
    };
    store
        .set_git(GitProvider::Github, policy.clone())
        .await
        .unwrap();
    assert_eq!(store.git(GitProvider::Github).await.unwrap(), policy);
    assert_eq!(
        store.git(GitProvider::Gitlab).await.unwrap(),
        GitPolicy::default()
    );
    // Exercise the exact preceding native schema in a disposable database.
    // Existing flags must survive the additive migration on either engine.
    macro_rules! previous_head {
        ($pool:expr) => {{
            for sql in [
                "DROP TABLE signoz_runtime_settings",
                "DROP TABLE skill_revisions",
                "DROP TABLE skill_sources",
                "ALTER TABLE github_accounts DROP COLUMN commit_name",
                "ALTER TABLE github_accounts DROP COLUMN commit_email",
                "ALTER TABLE gitlab_accounts DROP COLUMN commit_name",
                "ALTER TABLE gitlab_accounts DROP COLUMN commit_email",
                "ALTER TABLE github_runtime_settings DROP COLUMN commit_name",
                "ALTER TABLE github_runtime_settings DROP COLUMN commit_email",
                "ALTER TABLE gitlab_runtime_settings DROP COLUMN commit_name",
                "ALTER TABLE gitlab_runtime_settings DROP COLUMN commit_email",
                "UPDATE control_panel_schema SET version='0003_analyzer_r_identity'",
            ] {
                sqlx::query(sql).execute($pool).await.unwrap();
            }
        }};
    }
    match &db {
        Database::Postgres(pool) => previous_head!(pool),
        Database::Sqlite(pool) => previous_head!(pool),
    }
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    assert_eq!(store.git(GitProvider::Github).await.unwrap(), policy);
    assert_eq!(
        store.git(GitProvider::Gitlab).await.unwrap(),
        GitPolicy::default()
    );
    let configured = CommitIdentity {
        name: "Fixture Agent".into(),
        email: "agent@example.test".into(),
    };
    let configured_policy = GitPolicy {
        commit_identity: configured.clone(),
        ..policy.clone()
    };
    store
        .set_git(GitProvider::Github, configured_policy.clone())
        .await
        .unwrap();
    assert_eq!(
        store.git(GitProvider::Github).await.unwrap(),
        configured_policy
    );
    assert_eq!(
        store.git(GitProvider::Gitlab).await.unwrap(),
        GitPolicy::default()
    );
    for (name, email) in [
        ("Only name", ""),
        ("", "agent@example.test"),
        ("Bad <Name>", "agent@example.test"),
        ("Name", "invalid"),
        ("Name", "a@b@c"),
    ] {
        assert!(
            store
                .set_git(
                    GitProvider::Github,
                    GitPolicy {
                        commit_identity: CommitIdentity {
                            name: name.into(),
                            email: email.into()
                        },
                        ..policy.clone()
                    }
                )
                .await
                .is_err()
        );
        assert_eq!(
            store.git(GitProvider::Github).await.unwrap(),
            configured_policy
        );
    }
    store
        .set_git(GitProvider::Github, policy.clone())
        .await
        .unwrap();
    assert_eq!(store.git(GitProvider::Github).await.unwrap(), policy);
    let initial = store.grafana().await.unwrap();
    assert_eq!(initial.revision, 1);
    assert!(!initial.writes_enabled);
    let next = GrafanaPolicy {
        enabled_categories: vec!["Search".into(), "Dashboard".into()],
        writes_enabled: true,
        revision: 1,
    };
    let (a, b) = tokio::join!(store.set_grafana(next.clone()), store.set_grafana(next));
    assert_ne!(a.is_ok(), b.is_ok());
    let current = store.grafana().await.unwrap();
    assert_eq!(current.revision, 2);
    assert_eq!(current.enabled_categories, vec!["Dashboard", "Search"]);
    assert!(
        store
            .set_grafana(GrafanaPolicy {
                enabled_categories: vec!["Unknown".into()],
                ..current
            })
            .await
            .is_err()
    );
    assert_eq!(store.browser().await.unwrap(), BrowserPolicy::default());
    let browser = BrowserPolicy {
        external_enabled: true,
        external_mcp_url: "https://example.test/mcp".into(),
        ..Default::default()
    };
    let result = store
        .set_browser(browser.clone(), Some(" test-token "), false)
        .await
        .unwrap();
    assert!(result.extension_token_configured);
    assert_eq!(
        &*store.browser_launcher().await.unwrap().extension_token,
        "test-token"
    );
    assert!(
        serde_json::to_value(store.browser().await.unwrap())
            .unwrap()
            .get("extension_token")
            .is_none()
    );
    store
        .set_browser(browser.clone(), None, false)
        .await
        .unwrap();
    assert_eq!(
        &*store.browser_launcher().await.unwrap().extension_token,
        "test-token"
    );
    store
        .set_browser(browser, Some("ignored"), true)
        .await
        .unwrap();
    assert!(!store.browser().await.unwrap().extension_token_configured);
    assert!(
        store
            .browser_launcher()
            .await
            .unwrap()
            .extension_token
            .is_empty()
    );
    assert!(
        store
            .set_browser(
                BrowserPolicy {
                    external_enabled: true,
                    ..Default::default()
                },
                None,
                false
            )
            .await
            .is_err()
    );
    assert_eq!(store.audit().await.unwrap(), AuditPolicy::default());
    let audit = AuditPolicy {
        logging_enabled: false,
        logging_capture_payloads: false,
        logging_max_records: 100,
        ..Default::default()
    };
    store.set_audit(audit.clone()).await.unwrap();
    assert_eq!(store.audit().await.unwrap(), audit);
}
