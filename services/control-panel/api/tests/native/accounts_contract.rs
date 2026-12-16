use super::schema_fixture;

use briareus_control_panel_api::policies::CommitIdentity;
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

fn assert_provider_account_projection(
    account: &briareus_control_panel_api::accounts::AccountPublic,
    provider: Provider,
) {
    assert_eq!(account.alias, "mixed-case");
    let base = if provider == Provider::Github {
        "https://api.github.com"
    } else {
        "https://example.test"
    };
    assert_eq!(account.base_url, base);
    assert!(
        serde_json::to_value(account)
            .unwrap()
            .get("credential")
            .is_none()
    );
}

async fn assert_account_resolves_with_original_credential(
    accounts: &Accounts,
    provider: Provider,
    created: &briareus_control_panel_api::accounts::AccountPublic,
) {
    let resolved = accounts.resolve(provider, "MIXED-CASE").await.unwrap();
    assert_eq!(&*resolved.credential, "test-secret");
    assert_eq!(resolved.account, *created);
}

async fn created_provider_account(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
) -> briareus_control_panel_api::accounts::AccountPublic {
    let created = accounts
        .create(payload(provider, auth, "  Mixed-Case  ", " test-secret "))
        .await
        .unwrap();
    assert_provider_account_projection(&created, provider);
    assert_account_resolves_with_original_credential(accounts, provider, &created).await;
    assert!(matches!(
        accounts
            .create(payload(provider, auth, "mixed-case", "other"))
            .await,
        Err(AccountError::Conflict)
    ));
    created
}

fn account_timestamp(text: &str) -> chrono::NaiveDateTime {
    DateTime::parse_from_rfc3339(text).unwrap().naive_utc()
}

async fn assert_competing_updates(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
    created: &briareus_control_panel_api::accounts::AccountPublic,
) -> briareus_control_panel_api::accounts::AccountPublic {
    let expected = account_timestamp(&created.updated_at);
    let mut renamed = payload(provider, auth, "renamed", "");
    renamed.enabled = false;
    let competing = payload(provider, auth, "competing", "");
    let (first, second) = tokio::join!(
        accounts.update(provider, &created.id, renamed, Some(expected)),
        accounts.update(provider, &created.id, competing, Some(expected)),
    );
    assert_ne!(first.is_ok(), second.is_ok());
    let saved = first.or(second).unwrap();
    assert_eq!(saved.created_at, created.created_at);
    assert_ne!(saved.updated_at, created.updated_at);
    saved
}

async fn assert_stale_update_rejected(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
    created: &briareus_control_panel_api::accounts::AccountPublic,
) {
    let expected = account_timestamp(&created.updated_at);
    let stale = accounts
        .update(
            provider,
            &created.id,
            payload(provider, auth, "stale", ""),
            Some(expected),
        )
        .await;
    assert!(matches!(stale, Err(AccountError::Conflict)));
}

async fn assert_disabled_account(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
    created: &briareus_control_panel_api::accounts::AccountPublic,
    saved: &briareus_control_panel_api::accounts::AccountPublic,
) {
    let mut disabled = payload(provider, auth, "renamed", "");
    disabled.enabled = false;
    let saved = accounts
        .update(
            provider,
            &created.id,
            disabled,
            Some(account_timestamp(&saved.updated_at)),
        )
        .await
        .unwrap();
    assert!(!saved.enabled);
    assert!(matches!(
        accounts.resolve(provider, &created.id).await,
        Err(AccountError::NotFound)
    ));
    assert_eq!(accounts.list(Some(provider)).await.unwrap().count, 1);
}

async fn assert_reenabled_account(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
    created: &briareus_control_panel_api::accounts::AccountPublic,
) {
    let enabled = accounts
        .update(
            provider,
            &created.id,
            payload(provider, auth, "renamed", ""),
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
}

async fn exercise_provider_lifecycle(accounts: &Accounts) {
    for (provider, auth) in [
        (Provider::Github, AuthType::GithubApp),
        (Provider::Gitlab, AuthType::PrivateToken),
        (Provider::Grafana, AuthType::GrafanaServiceToken),
        (Provider::Coolify, AuthType::CoolifyApiToken),
        (Provider::Signoz, AuthType::SignozApiKey),
    ] {
        let created = created_provider_account(accounts, provider, auth).await;
        let saved = assert_competing_updates(accounts, provider, auth, &created).await;
        assert_stale_update_rejected(accounts, provider, auth, &created).await;
        assert_disabled_account(accounts, provider, auth, &created, &saved).await;
        assert_reenabled_account(accounts, provider, auth, &created).await;
        assert_eq!(
            accounts.delete(provider, &created.id).await.unwrap(),
            created.id
        );
        assert_eq!(accounts.list(Some(provider)).await.unwrap().count, 0);
    }
}

async fn assert_invalid_auth_pairings(accounts: &Accounts) {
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
}

async fn assert_credential_change_rejected(accounts: &Accounts, id: &str, change: AccountPayload) {
    assert!(matches!(
        accounts.candidate(change.clone(), id).await,
        Err(AccountError::Invalid(_))
    ));
    assert!(matches!(
        accounts.update(Provider::Github, id, change, None).await,
        Err(AccountError::Invalid(_))
    ));
}

async fn assert_stored_credential(accounts: &Accounts, id: &str, expected: &str) {
    let resolved = accounts.resolve(Provider::Github, id).await.unwrap();
    assert_eq!(resolved.credential.as_str(), expected);
}

async fn assert_new_token_preview(accounts: &Accounts, id: &str) -> AccountPayload {
    let candidate = payload(
        Provider::Github,
        AuthType::GithubToken,
        "switch-test",
        "fixture-new-token",
    );
    assert_eq!(
        accounts
            .candidate(candidate.clone(), id)
            .await
            .unwrap()
            .credential
            .as_str(),
        "fixture-new-token"
    );
    candidate
}

async fn assert_new_credential_replaces_old(accounts: &Accounts, id: &str) {
    let new_token = assert_new_token_preview(accounts, id).await;
    accounts
        .update(Provider::Github, id, new_token, None)
        .await
        .unwrap();
    assert_stored_credential(accounts, id, "fixture-new-token").await;
}

async fn assert_credential_replacement(accounts: &Accounts) {
    // An empty replacement may not rebind the stored secret to a different auth type or App ID.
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
    assert_credential_change_rejected(accounts, &app.id, token).await;
    let mut other_app = payload(Provider::Github, AuthType::GithubApp, "switch-test", "");
    other_app.external_id = "456".into();
    assert_credential_change_rejected(accounts, &app.id, other_app).await;
    assert_stored_credential(accounts, &app.id, "fixture-old-key").await;
    assert_new_credential_replaces_old(accounts, &app.id).await;
    accounts.delete(Provider::Github, &app.id).await.unwrap();
}

async fn identity_account_pair(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
) -> (
    briareus_control_panel_api::accounts::AccountPublic,
    briareus_control_panel_api::accounts::AccountPublic,
) {
    let first = accounts
        .create(payload(provider, auth, "identity-first", "first-secret"))
        .await
        .unwrap();
    let second = accounts
        .create(payload(provider, auth, "identity-second", "second-secret"))
        .await
        .unwrap();
    assert_eq!(first.commit_identity, Some(CommitIdentity::default()));
    (first, second)
}

async fn assert_identity_override_preserved(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
    first: &briareus_control_panel_api::accounts::AccountPublic,
    configured: &CommitIdentity,
) {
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
}

async fn assert_identity_of_other_account(
    accounts: &Accounts,
    provider: Provider,
    second: &briareus_control_panel_api::accounts::AccountPublic,
) {
    let resolved = accounts.resolve(provider, &second.id).await.unwrap();
    assert_eq!(
        resolved.account.commit_identity,
        Some(CommitIdentity::default())
    );
    assert_eq!(&*resolved.credential, "second-secret");
}

fn incomplete_commit_identity() -> CommitIdentity {
    CommitIdentity {
        name: "Incomplete".into(),
        email: "".into(),
    }
}
async fn assert_incomplete_override_rejected(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
    first: &briareus_control_panel_api::accounts::AccountPublic,
    configured: &CommitIdentity,
) {
    let mut invalid = payload(provider, auth, "identity-first", "");
    invalid.commit_identity = Some(incomplete_commit_identity());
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
        Some(configured.clone())
    );
}

async fn assert_identity_reset_preserves_secret(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
    first: &briareus_control_panel_api::accounts::AccountPublic,
) {
    let mut reset = payload(provider, auth, "identity-first", "");
    reset.commit_identity = Some(CommitIdentity::default());
    let saved = accounts
        .update(provider, &first.id, reset, None)
        .await
        .unwrap();
    assert_eq!(saved.commit_identity, Some(CommitIdentity::default()));
    let resolved = accounts.resolve(provider, &first.id).await.unwrap();
    assert_eq!(&*resolved.credential, "first-secret");
}

async fn exercise_commit_identity_provider(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
) {
    let (first, second) = identity_account_pair(accounts, provider, auth).await;
    let configured = CommitIdentity {
        name: "First Agent".into(),
        email: "first@example.test".into(),
    };
    assert_identity_override_preserved(accounts, provider, auth, &first, &configured).await;
    assert_identity_of_other_account(accounts, provider, &second).await;
    assert_incomplete_override_rejected(accounts, provider, auth, &first, &configured).await;
    assert_identity_reset_preserves_secret(accounts, provider, auth, &first).await;
    accounts.delete(provider, &first.id).await.unwrap();
    accounts.delete(provider, &second.id).await.unwrap();
}

async fn assert_commit_identity_isolation(accounts: &Accounts) {
    // Per-account overrides may not leak to a second account or credential.
    for (provider, auth) in [
        (Provider::Github, AuthType::GithubToken),
        (Provider::Gitlab, AuthType::PrivateToken),
    ] {
        exercise_commit_identity_provider(accounts, provider, auth).await;
    }
    let mut invalid_other = payload(
        Provider::Grafana,
        AuthType::GrafanaServiceToken,
        "invalid-identity",
        "fixture",
    );
    invalid_other.commit_identity = Some(CommitIdentity::default());
    assert!(accounts.create(invalid_other).await.is_err());
}

const PREDECESSOR_ACCOUNT_SQL: &[&str] = &[
    "DROP TABLE signoz_runtime_settings",
    "DROP TABLE skill_revisions",
    "DROP TABLE skill_sources",
    "ALTER TABLE github_accounts DROP COLUMN commit_name",
    "ALTER TABLE github_accounts DROP COLUMN commit_email",
    "ALTER TABLE gitlab_accounts DROP COLUMN commit_name",
    "ALTER TABLE gitlab_accounts DROP COLUMN commit_email",
    "UPDATE control_panel_schema SET version='0004_git_commit_identity'",
    "INSERT INTO github_runtime_settings(id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email) VALUES(1,TRUE,TRUE,FALSE,'Legacy GH','legacy-gh@example.test') ON CONFLICT(id) DO UPDATE SET commit_name=excluded.commit_name,commit_email=excluded.commit_email",
    "INSERT INTO gitlab_runtime_settings(id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email) VALUES(1,TRUE,TRUE,FALSE,'Legacy GL','legacy-gl@example.test') ON CONFLICT(id) DO UPDATE SET commit_name=excluded.commit_name,commit_email=excluded.commit_email",
];

const RESET_LEGACY_POLICY_SQL: &[&str] = &[
    "DELETE FROM github_runtime_settings WHERE id=1",
    "DELETE FROM gitlab_runtime_settings WHERE id=1",
];

async fn fixture_sql(db: &Database, statements: &[&'static str]) {
    for statement in statements {
        match db {
            Database::Postgres(pool) => {
                sqlx::query(*statement).execute(pool).await.unwrap();
            }
            Database::Sqlite(pool) => {
                sqlx::query(*statement).execute(pool).await.unwrap();
            }
        }
    }
}

type LegacyAccount = (
    Provider,
    briareus_control_panel_api::accounts::AccountPublic,
    AuthType,
);

async fn fixture_account(
    accounts: &Accounts,
    provider: Provider,
    auth: AuthType,
    alias: &str,
    credential: &str,
) -> briareus_control_panel_api::accounts::AccountPublic {
    accounts
        .create(payload(provider, auth, alias, credential))
        .await
        .unwrap()
}

async fn legacy_github_account(
    accounts: &Accounts,
) -> briareus_control_panel_api::accounts::AccountPublic {
    fixture_account(
        accounts,
        Provider::Github,
        AuthType::GithubToken,
        "migration-gh",
        "gh-secret",
    )
    .await
}
async fn legacy_gitlab_account(
    accounts: &Accounts,
) -> briareus_control_panel_api::accounts::AccountPublic {
    fixture_account(
        accounts,
        Provider::Gitlab,
        AuthType::PrivateToken,
        "migration-gl",
        "gl-secret",
    )
    .await
}
async fn legacy_account_pair(accounts: &Accounts) -> [LegacyAccount; 2] {
    let github = legacy_github_account(accounts).await;
    let gitlab = legacy_gitlab_account(accounts).await;
    [
        (Provider::Github, github, AuthType::GithubToken),
        (Provider::Gitlab, gitlab, AuthType::PrivateToken),
    ]
}
async fn upgrade_legacy_owner_database(db: &Database) {
    schema_fixture::restore_retired_tables(db).await;
    fixture_sql(db, PREDECESSOR_ACCOUNT_SQL).await;
    // Owner-store coverage must precede retirement of the Panel's old copies.
    schema_fixture::seed_owner_account_coverage(db).await;
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    schema_fixture::restore_compat_tables(db).await;
}

async fn assert_retired_account_stays_retired(
    accounts: &Accounts,
    provider: Provider,
    account: &briareus_control_panel_api::accounts::AccountPublic,
    auth: AuthType,
) {
    assert!(matches!(
        accounts.resolve(provider, &account.id).await,
        Err(AccountError::NotFound)
    ));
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
    accounts.delete(provider, &fresh.id).await.unwrap();
}

async fn assert_predecessor_migration(db: &Database, accounts: &Accounts) {
    // Revision 0004 copies old global pairs once; 0009 retires Panel rows.
    let old = legacy_account_pair(accounts).await;
    upgrade_legacy_owner_database(db).await;
    for (provider, account, auth) in old {
        assert_retired_account_stays_retired(accounts, provider, &account, auth).await;
    }
    // Later shared-DB contracts require default policy state.
    fixture_sql(db, RESET_LEGACY_POLICY_SQL).await;
}

async fn assert_invalid_provider_url(accounts: &Accounts) {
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

pub async fn exercise(db: Database) {
    let accounts = Accounts::new(
        db.clone(),
        CredentialCipher::new(&fernet::Fernet::generate_key()).unwrap(),
    );
    exercise_provider_lifecycle(&accounts).await;
    assert_invalid_auth_pairings(&accounts).await;
    assert_credential_replacement(&accounts).await;
    assert_commit_identity_isolation(&accounts).await;
    assert_predecessor_migration(&db, &accounts).await;
    assert_invalid_provider_url(&accounts).await;
}
