use super::*;

fn github(credential: &str) -> AccountPayload {
    AccountPayload {
        alias: "Fixture".into(),
        provider: Provider::Github,
        auth_type: AuthType::GithubToken,
        base_url: String::new(),
        external_id: String::new(),
        verify_tls: true,
        ca_cert_pem: String::new(),
        enabled: true,
        credential: Zeroizing::new(credential.into()),
        commit_identity: None,
    }
}

fn waylane_payload() -> AccountPayload {
    let mut payload = github("fixture-secret");
    payload.provider = Provider::Waylane;
    payload.auth_type = AuthType::WaylaneApiKey;
    payload.base_url = "https://panel.example.test/".into();
    payload.external_id = Uuid::new_v4().to_string();
    payload
}
#[test]
fn waylane_account_keeps_only_internal_uuid_and_verified_origin() {
    let payload = waylane_payload();
    let mutation = provider_account_mutation(payload.clone(), None).unwrap();
    assert_eq!(mutation.public.provider, "waylane");
    assert_eq!(mutation.public.auth_type, "waylane_api_key");
    assert_eq!(
        mutation.public.external_id.as_deref(),
        Some(payload.external_id.as_str())
    );
    assert!(
        !serde_json::to_string(&mutation.public)
            .unwrap()
            .contains("fixture-secret")
    );
}

#[test]
fn waylane_account_rejects_unverified_origins_and_signed_links() {
    let mut payload = waylane_payload();
    for url in [
        "http://panel.example.test",
        "https://panel.example.test/api",
        "https://example.test?test",
    ] {
        payload.base_url = url.into();
        assert!(provider_account_mutation(payload.clone(), None).is_err());
    }
    payload.base_url = "https://panel.example.test".into();
    payload.verify_tls = false;
    assert!(provider_account_mutation(payload.clone(), None).is_err());
    payload.verify_tls = true;
    payload.external_id = "https://example.test/sub/signed".into();
    assert!(provider_account_mutation(payload, None).is_err());
}
fn created_owner_account() -> briareus_provider_accounts::AccountMutation {
    let created = provider_account_mutation(github("fixture-token"), None).unwrap();
    assert_eq!(created.public.revision, 1);
    assert!(created.expected_revision.is_none());
    assert_eq!(created.public.base_url, "https://api.github.com");
    assert_eq!(
        created.credential.as_deref().map(String::as_str),
        Some("fixture-token")
    );
    created
}

fn owner_account_fixture() -> ProviderAccountPublic {
    let created = created_owner_account();
    ProviderAccountPublic {
        settings: Some(serde_json::json!({"fixture": "owner-defined"})),
        updated_at: "2026-12-05T05:28:09.054428Z".into(),
        created_at: "2026-12-05T05:26:33.617033Z".into(),
        revision: 1,
        commit_identity: Some(ProviderAccountCommitIdentity {
            name: "Fixture User".into(),
            email: "fixture@example.test".into(),
            account_id: Some(created.public.id.clone()),
        }),
        ..created.public
    }
}

fn assert_preserved_commit_identity(
    existing: &ProviderAccountPublic,
    changed: &ProviderAccountPublic,
) {
    assert_eq!(
        changed
            .commit_identity
            .as_ref()
            .map(|value| value.name.as_str()),
        Some("Fixture User")
    );
    assert_eq!(
        changed
            .commit_identity
            .as_ref()
            .and_then(|value| value.account_id.as_deref()),
        Some(existing.id.as_str())
    );
}

fn assert_unchanged_account_identity(existing: &ProviderAccountPublic) {
    let unchanged = provider_account_mutation(github(""), Some(existing)).unwrap();
    assert_eq!(unchanged.expected_revision, Some(1));
    assert_eq!(unchanged.public.revision, 2);
    assert_eq!(unchanged.public.id, existing.id);
    assert_eq!(unchanged.public.settings, existing.settings);
    assert_eq!(unchanged.public.created_at, existing.created_at);
    assert!(unchanged.credential.is_none());
    assert_preserved_commit_identity(existing, &unchanged.public);
}

fn assert_replacement_credential_required(existing: &ProviderAccountPublic) {
    let mut changed = github("");
    changed.auth_type = AuthType::GithubApp;
    changed.external_id = "123".into();
    assert!(matches!(
        provider_account_mutation(changed, Some(existing)),
        Err(AccountError::Invalid(_))
    ));
}

#[test]
fn owner_updates_preserve_immutable_identity_and_require_credential_on_auth_change() {
    let existing = owner_account_fixture();
    assert_unchanged_account_identity(&existing);
    assert_replacement_credential_required(&existing);
}

#[test]
fn owner_account_projection_preserves_public_fields_without_private_revision() {
    let owner = owner_account_fixture();
    let id = owner.id.clone();
    let view = AccountPublic::try_from(owner).unwrap();
    assert_eq!(view.id, id);
    assert_eq!(view.provider, Provider::Github);
    assert_eq!(view.auth_type, AuthType::GithubToken);
    assert_eq!(
        view.commit_identity.as_ref().map(|ci| ci.name.as_str()),
        Some("Fixture User")
    );
    let public_json = serde_json::to_value(view).unwrap();
    assert!(public_json.get("revision").is_none());
    assert!(public_json["commit_identity"].get("account_id").is_none());
}

#[test]
fn owner_account_projection_rejects_unknown_provider_and_auth_type() {
    let mut wrong_provider = owner_account_fixture();
    wrong_provider.provider = "unsupported".into();
    assert!(matches!(
        AccountPublic::try_from(wrong_provider),
        Err(AccountError::Storage)
    ));
    let mut wrong_auth = owner_account_fixture();
    wrong_auth.auth_type = "unsupported".into();
    assert!(matches!(
        AccountPublic::try_from(wrong_auth),
        Err(AccountError::Storage)
    ));
}

#[test]
fn owner_account_projection_covers_each_public_provider_name() {
    for provider in Provider::ALL {
        let serialized = serde_json::to_value(provider).unwrap();
        let name = serialized.as_str().unwrap();
        assert_eq!(provider_from_name(name).unwrap(), provider);
    }
}
