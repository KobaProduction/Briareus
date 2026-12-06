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
