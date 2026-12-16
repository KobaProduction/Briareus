//! Native owner-policy acceptance for SQLite/PostgreSQL.
//! Each scenario preserves the retired schema migration boundaries and revision checks.
use super::schema_fixture;
use briareus_control_panel_api::{crypto::CredentialCipher, database::Database, policies::*};

async fn migrate_and_restore(db: &Database) {
    db.migrate().await.unwrap();
    schema_fixture::restore_compat_tables(db).await;
}

async fn exec_legacy_sql(db: &Database, sql: &'static str) {
    match db {
        Database::Postgres(pool) => {
            sqlx::query(sql).execute(pool).await.unwrap();
        }
        Database::Sqlite(pool) => {
            sqlx::query(sql).execute(pool).await.unwrap();
        }
    }
}

async fn execute_legacy_statements(db: &Database, statements: &[&'static str]) {
    for statement in statements {
        exec_legacy_sql(db, statement).await;
    }
}

async fn assert_default_git_policies(store: &Policies) {
    for provider in [GitProvider::Github, GitProvider::Gitlab] {
        assert_eq!(store.git(provider).await.unwrap(), GitPolicy::default());
    }
}

async fn enable_signoz_grant(store: &Policies, initial: &SignozPolicy) -> SignozPolicy {
    let grant = SignozGrant {
        account_id: "fixture-signoz".into(),
        account_revision: "fixture-revision".into(),
        test_notifications_enabled: false,
    };
    let allowed = store
        .set_signoz(SignozPolicy {
            grants: vec![grant],
            revision: initial.revision,
        })
        .await
        .unwrap();
    assert_eq!(store.signoz().await.unwrap(), allowed);
    assert!(store.set_signoz(initial.clone()).await.is_err());
    allowed
}

async fn revoke_signoz_grants(store: &Policies, allowed: &SignozPolicy) {
    let revoked = store
        .set_signoz(SignozPolicy {
            grants: vec![],
            revision: allowed.revision,
        })
        .await
        .unwrap();
    assert!(revoked.grants.is_empty());
}

async fn restore_pre_signoz_schema(db: &Database) {
    schema_fixture::restore_retired_tables(db).await;
    // The same old schema and revision are exercised through both SQLx dialects.
    let script = "DROP TABLE signoz_runtime_settings; UPDATE control_panel_schema SET version='0006_skills_registry';";
    match db {
        Database::Postgres(pool) => {
            sqlx::raw_sql(script).execute(pool).await.unwrap();
        }
        Database::Sqlite(pool) => {
            sqlx::raw_sql(script).execute(pool).await.unwrap();
        }
    }
}

async fn verify_signoz_policy_and_migration(db: &Database, store: &Policies) {
    let initial = store.signoz().await.unwrap();
    assert!(initial.grants.is_empty());
    let allowed = enable_signoz_grant(store, &initial).await;
    revoke_signoz_grants(store, &allowed).await;
    restore_pre_signoz_schema(db).await;
    migrate_and_restore(db).await;
    assert_eq!(store.signoz().await.unwrap(), initial);
}

async fn verify_terminal_policy(store: &Policies) {
    assert_eq!(store.terminal().await.unwrap(), TerminalPolicy::default());
    let configured = TerminalPolicy {
        max_concurrent_processes: 7,
        max_exec_timeout_seconds: 300,
        max_job_runtime_seconds: 3600,
    };
    store.set_terminal(configured.clone()).await.unwrap();
    assert_eq!(store.terminal().await.unwrap(), configured);
    assert!(
        store
            .set_terminal(TerminalPolicy {
                max_concurrent_processes: 0,
                ..configured
            })
            .await
            .is_err()
    );
}

fn configured_git_identity() -> CommitIdentity {
    CommitIdentity {
        name: "Fixture Agent".into(),
        email: "agent@example.test".into(),
    }
}

async fn set_git_identity(store: &Policies, policy: &GitPolicy) -> GitPolicy {
    let configured = GitPolicy {
        commit_identity: configured_git_identity(),
        ..policy.clone()
    };
    store
        .set_git(GitProvider::Github, configured.clone())
        .await
        .unwrap();
    assert_eq!(store.git(GitProvider::Github).await.unwrap(), configured);
    assert_eq!(
        store.git(GitProvider::Gitlab).await.unwrap(),
        GitPolicy::default()
    );
    configured
}

async fn assert_invalid_git_identities(store: &Policies, base: &GitPolicy, configured: &GitPolicy) {
    for (name, email) in [
        ("Only name", ""),
        ("", "agent@example.test"),
        ("Bad <Name>", "agent@example.test"),
        ("Name", "invalid"),
        ("Name", "a@b@c"),
    ] {
        let invalid = GitPolicy {
            commit_identity: CommitIdentity {
                name: name.into(),
                email: email.into(),
            },
            ..base.clone()
        };
        assert!(store.set_git(GitProvider::Github, invalid).await.is_err());
        assert_eq!(store.git(GitProvider::Github).await.unwrap(), *configured);
    }
}

async fn verify_git_identity(store: &Policies, policy: GitPolicy) {
    let configured = set_git_identity(store, &policy).await;
    assert_invalid_git_identities(store, &policy, &configured).await;
    store
        .set_git(GitProvider::Github, policy.clone())
        .await
        .unwrap();
    assert_eq!(store.git(GitProvider::Github).await.unwrap(), policy);
}

const PREVIOUS_GIT_SCHEMA_STEPS: &[&str] = &[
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
];

async fn seed_previous_git_policy_schema(db: &Database) {
    schema_fixture::restore_retired_tables(db).await;
    execute_legacy_statements(db, PREVIOUS_GIT_SCHEMA_STEPS).await;
}

async fn assert_github_runtime_mutation_policy(store: &Policies) -> GitPolicy {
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
    policy
}

async fn verify_git_policy_and_migration(db: &Database, store: &Policies) {
    assert_default_git_policies(store).await;
    let policy = assert_github_runtime_mutation_policy(store).await;
    seed_previous_git_policy_schema(db).await;
    db.migrate().await.unwrap();
    migrate_and_restore(db).await;
    assert_default_git_policies(store).await;
    verify_git_identity(store, policy).await;
}

async fn assert_browser_extension_not_serialized(store: &Policies) {
    assert!(
        serde_json::to_value(store.browser().await.unwrap())
            .unwrap()
            .get("extension_token")
            .is_none()
    );
}

async fn verify_browser_token_retained(store: &Policies, browser: &BrowserPolicy) {
    let saved = store
        .set_browser(browser.clone(), Some(" test-token "), false)
        .await
        .unwrap();
    assert!(saved.extension_token_configured);
    assert_eq!(
        &*store.browser_launcher().await.unwrap().extension_token,
        "test-token"
    );
    assert_browser_extension_not_serialized(store).await;
    store
        .set_browser(browser.clone(), None, false)
        .await
        .unwrap();
    assert_eq!(
        &*store.browser_launcher().await.unwrap().extension_token,
        "test-token"
    );
}

async fn assert_browser_without_endpoint_is_rejected(store: &Policies) {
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
}

async fn verify_browser_token_revocation(store: &Policies, browser: BrowserPolicy) {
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
    assert_browser_without_endpoint_is_rejected(store).await;
}

async fn verify_browser_policy(store: &Policies) {
    assert_eq!(store.browser().await.unwrap(), BrowserPolicy::default());
    let browser = BrowserPolicy {
        external_enabled: true,
        external_mcp_url: "https://example.test/mcp".into(),
        ..Default::default()
    };
    verify_browser_token_retained(store, &browser).await;
    verify_browser_token_revocation(store, browser).await;
}

pub async fn exercise(db: Database) {
    let store = Policies::new(
        db.clone(),
        CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap(),
    );
    verify_signoz_policy_and_migration(&db, &store).await;
    verify_terminal_policy(&store).await;
    verify_git_policy_and_migration(&db, &store).await;
    // Grafana policy belongs to its Hand, never to the Panel schema.
    verify_browser_policy(&store).await;
}
