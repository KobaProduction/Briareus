//! Provider account contract shared by independently deployed Rust Hands.
//! Each Hand resolves authoritative accounts from its own owner-managed storage.
use std::future::Future;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::HandError;

#[derive(Clone, Deserialize)]
pub struct ResolvedAccount {
    pub id: String,
    pub alias: String,
    pub provider: String,
    pub auth_type: String,
    pub base_url: String,
    pub credential: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default = "enabled")]
    pub verify_tls: bool,
    pub ca_cert_pem: Option<String>,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub created_at: String,
    pub external_id: Option<String>,
}

fn enabled() -> bool {
    true
}

impl ResolvedAccount {
    /// Safe projection matching Python's AccountPublic fields.
    pub fn public(&self) -> Value {
        json!({
            "id": self.id,
            "alias": self.alias,
            "provider": self.provider,
            "auth_type": self.auth_type,
            "base_url": self.base_url,
            "external_id": self.external_id,
            "verify_tls": self.verify_tls,
            "ca_cert_pem": self.ca_cert_pem,
            "enabled": self.enabled,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }
}

/// Provider Hands implement owner-local account resolution; tests can use isolated fakes.
pub trait AccountDirectory: Send + Sync {
    fn provider(&self) -> &str;
    fn sources(&self) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn resolve(
        &self,
        selector: &str,
    ) -> impl Future<Output = Result<ResolvedAccount, HandError>> + Send;
}
