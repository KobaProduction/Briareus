use super::*;
use crate::model::AccountPublic;

fn fixture_public() -> AccountPublic {
    AccountPublic {
        settings: None,
        id: "00000000-0000-4000-8000-000000000001".into(),
        alias: "test".into(),
        provider: "coolify".into(),
        auth_type: "coolify_api_token".into(),
        base_url: "https://coolify.example.test".into(),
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

fn fixture_stored(p: &AccountPublic) -> ProviderAccountRow {
    ProviderAccountRow {
        id: p.id.clone(),
        alias: p.alias.clone(),
        revision: p.revision,
        enabled: p.enabled,
        public_json: serde_json::to_string(p).unwrap(),
        encrypted_credential: "never-hash-this-credential".into(),
    }
}

fn digest_of(p: &AccountPublic) -> String {
    manifest_digest(&[fixture_stored(p)], ProviderHand::Coolify).unwrap()
}

fn assert_digest_change(original: &AccountPublic, modified: &AccountPublic) {
    assert_ne!(digest_of(original), digest_of(modified));
}

#[test]
fn manifest_rejects_tampered_owner_metadata() {
    let public = fixture_public();
    let mut tampered = fixture_stored(&public);
    tampered.public_json = tampered
        .public_json
        .replace("coolify_api_token", "github_token");
    assert_eq!(
        manifest_digest(&[tampered], ProviderHand::Coolify),
        Err(ProviderAccountError::Storage)
    );
}

#[test]
fn manifest_ignores_ciphertext_but_never_secret_values() {
    let public = fixture_public();
    let mut row = fixture_stored(&public);
    let original_digest =
        manifest_digest(&[fixture_stored(&public)], ProviderHand::Coolify).unwrap();
    row.encrypted_credential = "different-ciphertext".into();
    assert_eq!(
        manifest_digest(&[row], ProviderHand::Coolify).unwrap(),
        original_digest
    );
}

#[test]
fn manifest_detects_all_public_metadata_changes_without_exposing_credentials() {
    let original = fixture_public();
    let mut modified = original.clone();
    modified.base_url = "https://changed.example.test".into();
    assert_digest_change(&original, &modified);
    modified = original.clone();
    modified.verify_tls = false;
    assert_digest_change(&original, &modified);
    modified = original.clone();
    modified.enabled = false;
    assert_digest_change(&original, &modified);
    modified = original.clone();
    modified.updated_at = "2026-12-07T02:00:00Z".into();
    assert_digest_change(&original, &modified);
}

const MCP_PUBLIC_FIELDS: [&str; 11] = [
    "alias",
    "auth_type",
    "base_url",
    "ca_cert_pem",
    "created_at",
    "enabled",
    "external_id",
    "id",
    "provider",
    "updated_at",
    "verify_tls",
];

#[test]
fn mcp_account_sources_match_legacy_public_wire_exactly() {
    let mut account = fixture_public();
    account.enabled = false;
    account.revision = 3;
    let row = mcp_account_projection(&account);
    let keys: Vec<_> = row
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, MCP_PUBLIC_FIELDS);
    assert!(row.get("revision").is_none());
    assert!(row.get("commit_identity").is_none());
    assert!(row.get("credential").is_none());
}

fn selector_row(id: &str, alias: &str) -> ProviderAccountRow {
    ProviderAccountRow {
        id: id.into(),
        alias: alias.into(),
        revision: 1,
        enabled: true,
        public_json: "{}".into(),
        encrypted_credential: "no-plaintext".into(),
    }
}

#[test]
fn ambiguous_id_and_alias_match_is_never_an_account_selection() {
    let a = selector_row("00000000-0000-4000-8000-000000000001", "first");
    let b = selector_row(
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000001",
    );
    assert_eq!(
        unique_match(vec![a, b]).err(),
        Some(ProviderAccountError::Conflict)
    );
    assert!(unique_match(Vec::new()).unwrap().is_none());
    assert!(
        unique_match(vec![selector_row("one", "alias")])
            .unwrap()
            .is_some()
    );
}
