//! Normalize account mutations before handing them over to the provider.
use super::*;
/// A handoff may inherit only metadata for the same provider identity.
fn inherit_provider_account_identity(
    payload: &mut AccountPayload,
    previous: Option<&ProviderAccountPublic>,
) -> Result<(), AccountError> {
    let Some(old) = previous else {
        return Ok(());
    };
    let provider = serde_json::to_value(payload.provider)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned));
    if provider != Some(old.provider.clone()) {
        return Err(AccountError::Invalid("provider cannot be changed"));
    }
    if payload.commit_identity.is_none() {
        payload.commit_identity = old.commit_identity.as_ref().map(|ci| CommitIdentity {
            name: ci.name.clone(),
            email: ci.email.clone(),
        });
    }
    Ok(())
}

fn stored_timestamp(value: &str) -> Result<NaiveDateTime, AccountError> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.naive_utc())
        .map_err(|_| AccountError::Storage)
}

fn provider_account_timestamps(
    previous: Option<&ProviderAccountPublic>,
) -> Result<(NaiveDateTime, NaiveDateTime), AccountError> {
    let created = previous
        .map(|p| stored_timestamp(&p.created_at))
        .transpose()?
        .unwrap_or_else(now);
    let last_updated = previous
        .map(|p| stored_timestamp(&p.updated_at))
        .transpose()?;
    let updated = last_updated.map_or_else(now, |old| {
        now().max(old + chrono::Duration::microseconds(1))
    });
    Ok((created, updated))
}

fn normalized_provider_account(
    payload: AccountPayload,
    previous: Option<&ProviderAccountPublic>,
) -> Result<(Account, Zeroizing<String>), AccountError> {
    let id = previous
        .map(|p| p.id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let (created, updated) = provider_account_timestamps(previous)?;
    Account::normalize(payload, id, created, updated)
}

fn sensitive_provider_settings_changed(
    account: &Account,
    previous: &ProviderAccountPublic,
) -> bool {
    account.auth_type.as_str() != previous.auth_type
        || account.base_url != previous.base_url
        || (!account.external_id.is_empty()
            && Some(account.external_id.as_str()) != previous.external_id.as_deref())
        || account.verify_tls != previous.verify_tls
        || (!account.ca_cert_pem.is_empty()
            && Some(account.ca_cert_pem.as_str()) != previous.ca_cert_pem.as_deref())
}

fn require_account_credential(
    account: &Account,
    secret: &str,
    previous: Option<&ProviderAccountPublic>,
) -> Result<(), AccountError> {
    if secret.is_empty() && previous.is_none() {
        return Err(AccountError::Invalid("credential is required"));
    }
    if let Some(old) = previous
        && secret.is_empty()
        && sensitive_provider_settings_changed(account, old)
    {
        return Err(AccountError::Invalid(
            "new credential required when authentication changes",
        ));
    }
    Ok(())
}

fn projected_commit_identity(public: &AccountPublic) -> Option<ProviderAccountCommitIdentity> {
    public.commit_identity.as_ref().and_then(|ci| {
        (!ci.name.is_empty()).then(|| ProviderAccountCommitIdentity {
            name: ci.name.clone(),
            email: ci.email.clone(),
            account_id: Some(public.id.clone()),
        })
    })
}

fn provider_account_name(provider: Provider) -> Result<String, AccountError> {
    serde_json::to_value(provider)
        .map_err(|_| AccountError::Storage)?
        .as_str()
        .map(str::to_owned)
        .ok_or(AccountError::Storage)
}

fn provider_account_projection(
    account: &Account,
    public: AccountPublic,
    previous: Option<&ProviderAccountPublic>,
) -> Result<ProviderAccountPublic, AccountError> {
    let provider = provider_account_name(public.provider)?;
    let commit_identity = projected_commit_identity(&public);
    Ok(ProviderAccountPublic {
        settings: previous.and_then(|p| p.settings.clone()),
        id: public.id,
        alias: public.alias,
        provider,
        auth_type: account.auth_type.as_str().to_owned(),
        base_url: public.base_url,
        external_id: public.external_id,
        verify_tls: public.verify_tls,
        ca_cert_pem: public.ca_cert_pem,
        enabled: public.enabled,
        created_at: previous.map_or(public.created_at.clone(), |p| p.created_at.clone()),
        updated_at: public.updated_at,
        commit_identity,
        revision: previous.map_or(1, |p| p.revision + 1),
    })
}

/// Normalize provider account changes without writing legacy Panel tables.
/// The owning Hand performs the final authoritative compare-and-swap.
pub(crate) fn provider_account_mutation(
    mut payload: AccountPayload,
    previous: Option<&ProviderAccountPublic>,
) -> Result<ProviderAccountMutation, AccountError> {
    inherit_provider_account_identity(&mut payload, previous)?;
    let (account, secret) = normalized_provider_account(payload, previous)?;
    let secret = secret.trim();
    require_account_credential(&account, secret, previous)?;
    let public = provider_account_projection(&account, account.public(), previous)?;
    Ok(ProviderAccountMutation {
        public,
        expected_revision: previous.map(|p| p.revision),
        credential: (!secret.is_empty()).then(|| Zeroizing::new(secret.to_owned())),
    })
}
