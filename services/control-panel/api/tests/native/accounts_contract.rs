use super::schema_fixture;

use briareus_control_panel_api::{
    accounts::{AccountError, AccountPayload, Accounts, AuthType, Provider},
    crypto::CredentialCipher,
    database::Database,
};
use chrono::DateTime;
use serde_json::json;

fn payload(provider: Provider, auth_type: AuthType, alias: &str, secret: &str) -> AccountPayload {
    serde_json::from_value(json!({
        "alias":alias,"provider":provider,"auth_type":auth_type,
        "base_url":if provider==Provider::Github {""} else {"https://example.test/"},
        "external_id":if auth_type==AuthType::GithubApp {"123"} else {""},
        "credential":secret,
    }))
    .unwrap()
}

pub async fn exercise(db: Database) {
    let accounts = Accounts::new(
        db.clone(),
        CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap(),
    );
    for (provider, auth_type) in [
        (Provider::Github, AuthType::GithubApp),
        (Provider::Gitlab, AuthType::PrivateToken),
        (Provider::Grafana, AuthType::GrafanaServiceToken),
        (Provider::Coolify, AuthType::CoolifyApiToken),
        (Provider::Signoz, AuthType::SignozApiKey),
    ] {
        let created = accounts
            .create(payload(
                provider,
                auth_type,
                "  Mixed-Case  ",
                " test-secret ",
            ))
            .await
            .unwrap();
        assert_eq!(created.alias, "mixed-case");
        assert_eq!(
            created.base_url,
            if provider == Provider::Github {
                "https://api.github.com"
            } else {
                "https://example.test"
            }
        );
        let public = serde_json::to_value(&created).unwrap();
        assert!(public.get("credential").is_none());
        let resolved = accounts.resolve(provider, "MIXED-CASE").await.unwrap();
        assert_eq!(&*resolved.credential, "test-secret");
        assert_eq!(resolved.account, created);
        assert!(matches!(
            accounts
                .create(payload(provider, auth_type, "mixed-case", "other"))
                .await,
            Err(AccountError::Conflict)
        ));
        let expected = DateTime::parse_from_rfc3339(&created.updated_at)
            .unwrap()
            .naive_utc();
        let mut a = payload(provider, auth_type, "renamed", "");
        a.enabled = false;
        let b = payload(provider, auth_type, "competing", "");
        let (first, second) = tokio::join!(
            accounts.update(provider, &created.id, a, Some(expected)),
            accounts.update(provider, &created.id, b, Some(expected))
        );
        assert_ne!(first.is_ok(), second.is_ok());
        let saved = first.or(second).unwrap();
        assert_eq!(saved.created_at, created.created_at);
        assert_ne!(saved.updated_at, created.updated_at);
        assert!(matches!(
            accounts
                .update(
                    provider,
                    &created.id,
                    payload(provider, auth_type, "stale", ""),
                    Some(expected)
                )
                .await,
            Err(AccountError::Conflict)
        ));
        let current = DateTime::parse_from_rfc3339(&saved.updated_at)
            .unwrap()
            .naive_utc();
        let mut disabled = payload(provider, auth_type, "renamed", "");
        disabled.enabled = false;
        let saved = accounts
            .update(provider, &created.id, disabled, Some(current))
            .await
            .unwrap();
        assert!(!saved.enabled);
        assert!(matches!(
            accounts.resolve(provider, &created.id).await,
            Err(AccountError::NotFound)
        ));
        assert_eq!(accounts.list(Some(provider)).await.unwrap().count, 1);
        let enabled = accounts
            .update(
                provider,
                &created.id,
                payload(provider, auth_type, "renamed", ""),
                None,
            )
            .await
            .unwrap();
        assert!(enabled.enabled);
        assert_eq!(
            &*accounts
                .resolve(provider, &created.id)
                .await
                .unwrap()
                .credential,
            "test-secret"
        );
        assert_eq!(
            accounts.delete(provider, &created.id).await.unwrap(),
            created.id
        );
        assert_eq!(accounts.list(Some(provider)).await.unwrap().count, 0);
    }
    assert!(matches!(
        accounts
            .create(payload(
                Provider::Github,
                AuthType::PrivateToken,
                "bad",
                "test"
            ))
            .await,
        Err(AccountError::Invalid(_))
    ));
    assert!(matches!(
        accounts
            .create(payload(Provider::Github, AuthType::GithubToken, "bad", ""))
            .await,
        Err(AccountError::Invalid(_))
    ));
    // A blank replacement cannot rebind a stored key to a different auth type or App ID.
    let app = accounts
        .create(payload(
            Provider::Github,
            AuthType::GithubApp,
            "switch-test",
            "fixture-old-key",
        ))
        .await
        .unwrap();
    let token = payload(Provider::Github, AuthType::GithubToken, "switch-test", "");
    assert!(matches!(
        accounts.candidate(token.clone(), &app.id).await,
        Err(AccountError::Invalid(_))
    ));
    assert!(matches!(
        accounts
            .update(Provider::Github, &app.id, token, None)
            .await,
        Err(AccountError::Invalid(_))
    ));
    let mut other_app = payload(Provider::Github, AuthType::GithubApp, "switch-test", "");
    other_app.external_id = "456".into();
    assert!(matches!(
        accounts.candidate(other_app.clone(), &app.id).await,
        Err(AccountError::Invalid(_))
    ));
    assert!(matches!(
        accounts
            .update(Provider::Github, &app.id, other_app, None)
            .await,
        Err(AccountError::Invalid(_))
    ));
    assert_eq!(
        &*accounts
            .resolve(Provider::Github, &app.id)
            .await
            .unwrap()
            .credential,
        "fixture-old-key"
    );
    let new_token = payload(
        Provider::Github,
        AuthType::GithubToken,
        "switch-test",
        "fixture-new-token",
    );
    assert_eq!(
        &*accounts
            .candidate(new_token.clone(), &app.id)
            .await
            .unwrap()
            .credential,
        "fixture-new-token"
    );
    accounts
        .update(Provider::Github, &app.id, new_token, None)
        .await
        .unwrap();
    assert_eq!(
        &*accounts
            .resolve(Provider::Github, &app.id)
            .await
            .unwrap()
            .credential,
        "fixture-new-token"
    );
    accounts.delete(Provider::Github, &app.id).await.unwrap();

    // Per-account overrides must not select a different credential or leak
    // to another account, even within the same provider.
    use briareus_control_panel_api::policies::CommitIdentity;
    for (provider, auth) in [
        (Provider::Github, AuthType::GithubToken),
        (Provider::Gitlab, AuthType::PrivateToken),
    ] {
        let first = accounts
            .create(payload(provider, auth, "identity-first", "first-secret"))
            .await
            .unwrap();
        let second = accounts
            .create(payload(provider, auth, "identity-second", "second-secret"))
            .await
            .unwrap();
        assert_eq!(first.commit_identity, Some(CommitIdentity::default()));
        let configured = CommitIdentity {
            name: "First Agent".into(),
            email: "first@example.test".into(),
        };
        let mut edit = payload(provider, auth, "identity-first", "");
        edit.commit_identity = Some(configured.clone());
        let saved = accounts
            .update(provider, &first.id, edit, None)
            .await
            .unwrap();
        assert_eq!(saved.commit_identity, Some(configured.clone()));
        let legacy = payload(provider, auth, "identity-first", "");
        let candidate = accounts.candidate(legacy.clone(), &first.id).await.unwrap();
        assert_eq!(candidate.account.commit_identity, Some(configured.clone()));
        assert_eq!(&*candidate.credential, "first-secret");
        let saved = accounts
            .update(provider, &first.id, legacy, None)
            .await
            .unwrap();
        assert_eq!(saved.commit_identity, Some(configured.clone()));
        assert_eq!(
            accounts
                .resolve(provider, &second.id)
                .await
                .unwrap()
                .account
                .commit_identity,
            Some(CommitIdentity::default())
        );
        assert_eq!(
            &*accounts
                .resolve(provider, &second.id)
                .await
                .unwrap()
                .credential,
            "second-secret"
        );
        let mut invalid = payload(provider, auth, "identity-first", "");
        invalid.commit_identity = Some(CommitIdentity {
            name: "Incomplete".into(),
            email: "".into(),
        });
        assert!(
            accounts
                .update(provider, &first.id, invalid, None)
                .await
                .is_err()
        );
        assert_eq!(
            accounts
                .public(provider, &first.id)
                .await
                .unwrap()
                .commit_identity,
            Some(configured)
        );
        let mut reset = payload(provider, auth, "identity-first", "");
        reset.commit_identity = Some(CommitIdentity::default());
        assert_eq!(
            accounts
                .update(provider, &first.id, reset, None)
                .await
                .unwrap()
                .commit_identity,
            Some(CommitIdentity::default())
        );
        assert_eq!(
            &*accounts
                .resolve(provider, &first.id)
                .await
                .unwrap()
                .credential,
            "first-secret"
        );
        accounts.delete(provider, &first.id).await.unwrap();
        accounts.delete(provider, &second.id).await.unwrap();
    }
    let mut invalid_other = payload(
        Provider::Grafana,
        AuthType::GrafanaServiceToken,
        "invalid-identity",
        "fixture",
    );
    invalid_other.commit_identity = Some(CommitIdentity::default());
    assert!(accounts.create(invalid_other).await.is_err());

    // Revision 0004 copies old global pairs once; new accounts default to automatic.
    let github = accounts
        .create(payload(
            Provider::Github,
            AuthType::GithubToken,
            "migration-gh",
            "gh-secret",
        ))
        .await
        .unwrap();
    let gitlab = accounts
        .create(payload(
            Provider::Gitlab,
            AuthType::PrivateToken,
            "migration-gl",
            "gl-secret",
        ))
        .await
        .unwrap();
    schema_fixture::restore_retired_tables(&db).await;
    macro_rules! previous_head {
        ($pool:expr) => {{
            for sql in ["DROP TABLE signoz_runtime_settings", "DROP TABLE skill_revisions", "DROP TABLE skill_sources", "ALTER TABLE github_accounts DROP COLUMN commit_name", "ALTER TABLE github_accounts DROP COLUMN commit_email", "ALTER TABLE gitlab_accounts DROP COLUMN commit_name", "ALTER TABLE gitlab_accounts DROP COLUMN commit_email", "UPDATE control_panel_schema SET version='0004_git_commit_identity'", "INSERT INTO github_runtime_settings(id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email) VALUES(1,TRUE,TRUE,FALSE,'Legacy GH','legacy-gh@example.test') ON CONFLICT(id) DO UPDATE SET commit_name=excluded.commit_name,commit_email=excluded.commit_email", "INSERT INTO gitlab_runtime_settings(id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email) VALUES(1,TRUE,TRUE,FALSE,'Legacy GL','legacy-gl@example.test') ON CONFLICT(id) DO UPDATE SET commit_name=excluded.commit_name,commit_email=excluded.commit_email"] {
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
    for (provider, account, name, email, secret, auth) in [
        (
            Provider::Github,
            github,
            "Legacy GH",
            "legacy-gh@example.test",
            "gh-secret",
            AuthType::GithubToken,
        ),
        (
            Provider::Gitlab,
            gitlab,
            "Legacy GL",
            "legacy-gl@example.test",
            "gl-secret",
            AuthType::PrivateToken,
        ),
    ] {
        let restored = accounts.resolve(provider, &account.id).await.unwrap();
        assert_eq!(
            restored.account.commit_identity,
            Some(CommitIdentity {
                name: name.into(),
                email: email.into()
            })
        );
        assert_eq!(&*restored.credential, secret);
        assert_eq!(restored.account.updated_at, account.updated_at);
        let fresh = accounts
            .create(payload(
                provider,
                auth,
                "new-after-migration",
                "fresh-secret",
            ))
            .await
            .unwrap();
        assert_eq!(fresh.commit_identity, Some(CommitIdentity::default()));
        accounts.delete(provider, &account.id).await.unwrap();
        accounts.delete(provider, &fresh.id).await.unwrap();
    }
    // These are fixture rows; later shared-DB contracts expect defaults.
    macro_rules! clear_legacy {
        ($pool:expr) => {{
            for sql in [
                "DELETE FROM github_runtime_settings WHERE id=1",
                "DELETE FROM gitlab_runtime_settings WHERE id=1",
            ] {
                sqlx::query(sql).execute($pool).await.unwrap();
            }
        }};
    }
    match &db {
        Database::Postgres(pool) => clear_legacy!(pool),
        Database::Sqlite(pool) => clear_legacy!(pool),
    }

    let mut invalid = payload(
        Provider::Grafana,
        AuthType::GrafanaServiceToken,
        "bad",
        "test",
    );
    invalid.base_url = "https://user:password@example.test/".into();
    assert!(matches!(
        accounts.create(invalid).await,
        Err(AccountError::Invalid(_))
    ));
    assert_eq!(accounts.list(None).await.unwrap().count, 0);
}
