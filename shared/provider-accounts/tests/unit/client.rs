use super::*;

fn assert_fixed_owner_management_destinations(owner: ProviderHand) {
    let client = ProviderAccountAdminClient::new(owner, "private-fixture-token").unwrap();
    let host = owner.private_host();
    assert_eq!(
        client.destination("state").unwrap().as_str(),
        format!("http://{host}:8000/internal/owner-accounts/v1/state")
    );
    let id = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        client
            .destination(&format!("accounts/{id}/verify"))
            .unwrap()
            .as_str(),
        format!("http://{host}:8000/internal/owner-accounts/v1/accounts/{id}/verify")
    );
}

fn assert_management_routes_reject_injection(owner: ProviderHand) {
    let client = ProviderAccountAdminClient::new(owner, "private-fixture-token").unwrap();
    for route in [
        "https://outside.example.test/steal",
        "../accounts",
        "/internal/accounts",
        "accounts?next=http://outside.example.test",
        "accounts#fragment",
        "accounts\\backslash",
    ] {
        assert!(client.destination(route).is_err());
    }
}

#[test]
fn management_tokens_reject_empty_untrimmed_or_multiline_values() {
    for token in ["", "bad\nheader", " bad"] {
        assert!(ProviderAccountAdminClient::new(ProviderHand::Coolify, token).is_err());
    }
}

#[test]
fn management_destinations_are_exact_private_owner_hosts() {
    for owner in ProviderHand::ALL {
        assert_fixed_owner_management_destinations(owner);
        assert_management_routes_reject_injection(owner);
    }
}

#[tokio::test]
async fn unrepresentable_revocation_revision_is_rejected_before_network() {
    let client =
        ProviderAccountAdminClient::new(ProviderHand::Coolify, "private-fixture-token").unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        client.revoke(&id, i64::MAX).await,
        Err(ProviderAccountError::Invalid)
    );
}

#[tokio::test]
async fn signoz_policy_overflow_is_rejected_before_network() {
    let client = ProviderAccountAdminClient::new(ProviderHand::Signoz, "fixture-token").unwrap();
    let policy = SignozRuntimePolicy {
        grants: Vec::new(),
        revision: 1,
    };
    assert_eq!(
        client.update_signoz_policy(i32::MAX, &policy).await,
        Err(ProviderAccountError::Invalid)
    );
}

#[tokio::test]
async fn policy_revision_overflow_is_rejected_without_network() {
    let git = ProviderAccountAdminClient::new(ProviderHand::Github, "fixture-token").unwrap();
    let policy = GitRuntimePolicy {
        revision: 1,
        local_first_guidance: true,
        local_git_transport_enabled: false,
        remote_source_mutations_enabled: false,
    };
    assert_eq!(
        git.update_git_policy(i64::MAX, &policy).await,
        Err(ProviderAccountError::Invalid)
    );
}
