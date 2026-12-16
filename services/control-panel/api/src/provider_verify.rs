//! Read-only provider verification. Never forward provider bodies or credentials.
mod diagnostics;
mod identity;
mod projection;
#[cfg(test)]
mod tests;
mod transport;

pub use diagnostics::{VerifyError, VerifyErrorKind};

use crate::accounts::ResolvedAccount;
use serde_json::{Value, json};

pub async fn verify(account: &ResolvedAccount) -> Result<Value, VerifyError> {
    let identity = &account.account;
    let http = transport::verification_http_client(identity)?;
    let request = transport::verification_request(&http, identity, &account.credential)?;
    let response = transport::bounded_json(request, identity.auth_type).await?;
    let default_identity = identity::default_commit_identity(&http, identity, &response).await;
    let mut result = projection::provider_verification_result(identity, response)?;
    if identity.provider.supports_commit_identity() {
        result["default_commit_identity"] = json!(default_identity);
    }
    Ok(result)
}
