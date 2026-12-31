use super::*;

fn fixture_auth_type(owner: ProviderHand) -> &'static str {
    match owner {
        ProviderHand::Extension(_) => unreachable!("built-in fixtures only"),
        ProviderHand::Waylane => "waylane_api_key",
        ProviderHand::Coolify => "coolify_api_token",
        ProviderHand::Github => "github_token",
        ProviderHand::Gitlab => "private_token",
        ProviderHand::Grafana => "grafana_service_token",
        ProviderHand::Signoz => "signoz_api_key",
    }
}

fn fixture_public(owner: ProviderHand) -> AccountPublic {
    AccountPublic {
        settings: None,
        id: Uuid::new_v4().to_string(),
        alias: "test-owner".into(),
        provider: owner.provider().into(),
        auth_type: fixture_auth_type(owner).into(),
        base_url: "https://api.github.com".into(),
        external_id: None,
        verify_tls: true,
        ca_cert_pem: None,
        enabled: true,
        created_at: "2026-12-07T01:00:00Z".into(),
        updated_at: "2026-12-07T01:00:00Z".into(),
        commit_identity: None,
        revision: 1,
    }
}

fn account(owner: ProviderHand) -> ImportAccount {
    ImportAccount {
        public: fixture_public(owner),
        credential: Zeroizing::new("example-credential".to_string()),
    }
}

fn assert_invalid_public(owner: ProviderHand, change: impl FnOnce(&mut AccountPublic)) {
    let mut public = account(owner).public;
    change(&mut public);
    assert_eq!(public.validate(owner), Err(ProviderAccountError::Invalid));
}

#[test]
fn malformed_identity_and_metadata_are_rejected() {
    for alias in ["", "UPPER", ".leading", "../path"] {
        assert_invalid_public(ProviderHand::Gitlab, |p| p.alias = alias.into());
    }
    assert_invalid_public(ProviderHand::Github, |p| p.alias = "a".repeat(129));
    assert_invalid_public(ProviderHand::Github, |p| p.id = "not-a-uuid".into());
    assert_invalid_public(ProviderHand::Github, |p| p.revision = 0);
    assert_invalid_public(ProviderHand::Github, |p| p.revision = i64::MAX);
    assert_invalid_public(ProviderHand::Github, |p| p.created_at = "yesterday".into());
    assert_invalid_public(ProviderHand::Github, |p| p.updated_at = "tomorrow".into());
    assert_invalid_public(ProviderHand::Github, |p| {
        p.external_id = Some("x".repeat(513))
    });
    assert_invalid_public(ProviderHand::Github, |p| {
        p.ca_cert_pem = Some("x".repeat(65_537))
    });
}

#[test]
fn provider_urls_reject_unsafe_authority_and_query_parts() {
    for url in [
        "file:///tmp/token",
        "https://operator:password@provider.test/",
        "https://provider.test/?token=hidden",
        "https://provider.test/#secret",
        "https://",
    ] {
        assert_invalid_public(ProviderHand::Gitlab, |p| p.base_url = url.into());
    }
    let mut public = account(ProviderHand::Gitlab).public;
    public.base_url = "http://gitlab.test.local/".into();
    assert_eq!(public.validate(ProviderHand::Gitlab), Ok(()));
}

#[test]
fn github_origin_tls_and_app_installation_are_mandatory() {
    assert_invalid_public(ProviderHand::Github, |p| {
        p.base_url = "https://api.github.com/v3".into()
    });
    assert_invalid_public(ProviderHand::Github, |p| p.verify_tls = false);
    assert_invalid_public(ProviderHand::Github, |p| {
        p.ca_cert_pem = Some("custom".into())
    });
    assert_invalid_public(ProviderHand::Github, |p| p.auth_type = "github_app".into());
    let mut public = account(ProviderHand::Github).public;
    public.auth_type = "github_app".into();
    public.external_id = Some("12345".into());
    assert_eq!(public.validate(ProviderHand::Github), Ok(()));
}

fn set_commit_identity(public: &mut AccountPublic, name: String, email: String) {
    public.commit_identity = Some(CommitIdentity {
        name,
        email,
        account_id: None,
    });
}

#[test]
fn commit_identity_enforces_lengths_and_matching_name_email() {
    assert_invalid_public(ProviderHand::Gitlab, |p| {
        set_commit_identity(p, String::new(), "agent@example.test".into());
    });
    assert_invalid_public(ProviderHand::Gitlab, |p| {
        set_commit_identity(p, "x".repeat(257), "agent@example.test".into());
    });
    assert_invalid_public(ProviderHand::Gitlab, |p| {
        set_commit_identity(p, "Agent".into(), "x".repeat(321));
    });
}

#[test]
fn credential_reuse_requires_unchanged_transport_and_no_reenable() {
    let mut previous = account(ProviderHand::Github).public;
    let mut next = previous.clone();
    assert!(previous.permits_credential_reuse_for(&next));
    next.ca_cert_pem = Some("modified-root".into());
    assert!(!previous.permits_credential_reuse_for(&next));
    next = previous.clone();
    previous.enabled = false;
    assert!(!previous.permits_credential_reuse_for(&next));
    next.enabled = false;
    assert!(previous.permits_credential_reuse_for(&next));
}
#[test]
fn all_owner_identities_have_distinct_fixed_schemas_and_valid_wire() {
    let mut schemas = std::collections::BTreeSet::new();
    for owner in ProviderHand::ALL {
        assert!(schemas.insert(owner.schema()));
        assert!(account(owner).validate(owner).is_ok());
        let mut invalid = account(owner);
        invalid.public.provider = "different".into();
        assert_eq!(invalid.validate(owner), Err(ProviderAccountError::Invalid));
        invalid.public.provider = owner.provider().into();
        invalid.public.alias = "../injection".into();
        assert_eq!(invalid.validate(owner), Err(ProviderAccountError::Invalid));
    }
}
#[test]
fn cipher_is_randomized_and_never_uses_another_owner_key() {
    let a = CredentialCipher::new(&Fernet::generate_key()).unwrap();
    let b = CredentialCipher::new(&Fernet::generate_key()).unwrap();
    let first = a.encrypt("пример secret");
    let second = a.encrypt("пример secret");
    assert_ne!(first, second);
    assert_eq!(a.decrypt(&first).unwrap().as_str(), "пример secret");
    assert_eq!(
        b.decrypt(&first).err(),
        Some(ProviderAccountError::Credential)
    );
    assert_eq!(
        a.decrypt("invalid").err(),
        Some(ProviderAccountError::Credential)
    );
    assert_eq!(
        CredentialCipher::new("invalid").err(),
        Some(ProviderAccountError::Credential)
    );
}
#[test]
fn plaintext_is_not_serializable_via_public_projection() {
    let a = account(ProviderHand::Coolify);
    let s = serde_json::to_string(&a.public).unwrap();
    assert!(!s.contains("example-credential"));
    assert!(!s.contains("credential"));
}

#[test]
fn typed_handoff_never_serializes_credentials_in_a_public_record() {
    let input = account(ProviderHand::Coolify);
    let wire = serde_json::json!({
        "public": input.public,
        "credential": "private value"
    });
    let saved: ImportAccount = serde_json::from_value(wire).unwrap();
    assert_eq!(saved.validate(ProviderHand::Coolify), Ok(()));
    assert_eq!(saved.credential.as_str(), "private value");
    let projected = serde_json::to_string(&saved.public).unwrap();
    assert!(!projected.contains("private value"));
    assert!(!projected.contains("credential"));

    let malformed = serde_json::json!({
        "public": saved.public,
        "credential": "x",
        "source": "other-owner"
    });
    assert!(serde_json::from_value::<ImportAccount>(malformed).is_err());
}

fn github_with_mismatched_commit_identity() -> ImportAccount {
    let mut account = account(ProviderHand::Github);
    account.public.commit_identity = Some(CommitIdentity {
        name: "Agent".into(),
        email: "agent@example.test".into(),
        account_id: Some(Uuid::new_v4().to_string()),
    });
    account
}

#[test]
fn github_account_rejects_foreign_authentication_type() {
    let mut account = github_with_mismatched_commit_identity();
    account.public.commit_identity.as_mut().unwrap().account_id = Some(account.public.id.clone());
    account.public.auth_type = "private_token".into();
    assert_eq!(
        account.validate(ProviderHand::Github),
        Err(ProviderAccountError::Invalid)
    );
}

#[test]
fn non_git_provider_rejects_commit_identity_or_empty_secret() {
    let mut account = account(ProviderHand::Coolify);
    account.public.commit_identity = github_with_mismatched_commit_identity()
        .public
        .commit_identity;
    assert_eq!(
        account.validate(ProviderHand::Coolify),
        Err(ProviderAccountError::Invalid)
    );
    account.public.commit_identity = None;
    account.credential = Zeroizing::new(String::new());
    assert_eq!(
        account.validate(ProviderHand::Coolify),
        Err(ProviderAccountError::Invalid)
    );
}

#[test]
fn commit_identity_and_auth_changes_require_exact_owner_and_account() {
    let mut account = github_with_mismatched_commit_identity();
    assert_eq!(
        account.validate(ProviderHand::Github),
        Err(ProviderAccountError::Invalid)
    );
    account.public.commit_identity.as_mut().unwrap().account_id = Some(account.public.id.clone());
    assert_eq!(account.validate(ProviderHand::Github), Ok(()));
}

#[test]
fn mutation_wire_is_explicit_and_never_uses_an_implicit_credential() {
    let a = account(ProviderHand::Coolify);
    let request = serde_json::json!({
        "public": a.public,
        "expected_revision": 5
    });
    let parsed: AccountMutation = serde_json::from_value(request).unwrap();
    assert_eq!(parsed.validate(ProviderHand::Coolify), Ok(()));
    assert!(parsed.credential.is_none());
    let serialized_public = serde_json::to_value(&parsed.public).unwrap();
    assert!(serialized_public.get("credential").is_none());
}
