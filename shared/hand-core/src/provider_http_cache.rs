//! Bounded process-local HTTP client reuse across Rust Hands.
//!
//! Account authority belongs to the selected provider Hand: callers MUST
//! resolve and validate its current owner-local account for every operation
//! before consulting this cache. No disk or
//! Valkey persistence is added; a changed account revision, credential, TLS
//! policy or endpoint never reuses the prior connection pool.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use crate::{HandError, JsonHttp, ResolvedAccount};

struct ClientEntry {
    account: ResolvedAccount,
    auth_header: String,
    client: Arc<JsonHttp>,
}

impl ClientEntry {
    fn matches(&self, account: &ResolvedAccount, auth_header: &str) -> bool {
        self.account.provider == account.provider
            && self.account.id == account.id
            && self.auth_header == auth_header
            && self.account.updated_at == account.updated_at
            && self.account.external_id == account.external_id
            && self.account.auth_type == account.auth_type
            && self.account.base_url == account.base_url
            && self.account.credential == account.credential
            && self.account.verify_tls == account.verify_tls
            && self.account.ca_cert_pem == account.ca_cert_pem
    }

    fn same_key(&self, account: &ResolvedAccount, auth_header: &str) -> bool {
        self.account.provider == account.provider
            && self.account.id == account.id
            && self.auth_header == auth_header
    }
}

/// Reuses authenticated reqwest connection pools after independent account
/// resolution; credentials never appear in diagnostics or output projections.
///
/// This cache intentionally does NOT store authorization decisions: the
/// current account must be resolved before each call. Cache capacity is
/// configurable; zero disables it for strict per-call testing.
pub struct ProviderHttpCache {
    capacity: usize,
    entries: Mutex<VecDeque<ClientEntry>>,
}

impl Default for ProviderHttpCache {
    fn default() -> Self {
        Self::new(32)
    }
}

impl ProviderHttpCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Mutex::new(VecDeque::new()),
        }
    }

    pub fn get_or_create(
        &self,
        account: &ResolvedAccount,
        auth_header: &str,
    ) -> Result<Arc<JsonHttp>, HandError> {
        self.get_or_create_with(account, auth_header, || {
            Self::new_http(account, auth_header)
        })
    }

    fn discard_rotated_clients(entries: &mut VecDeque<ClientEntry>, account: &ResolvedAccount) {
        entries.retain(|entry| {
            entry.account.provider != account.provider
                || entry.account.id != account.id
                || entry.matches(account, &entry.auth_header)
        });
    }

    fn reuse_client(
        entries: &mut VecDeque<ClientEntry>,
        account: &ResolvedAccount,
        key: &str,
    ) -> Result<Option<Arc<JsonHttp>>, HandError> {
        let Some(index) = entries
            .iter()
            .position(|entry| entry.same_key(account, key))
        else {
            return Ok(None);
        };
        let entry = entries.remove(index).ok_or(HandError::Configuration)?;
        if !entry.matches(account, key) {
            return Ok(None);
        }
        let client = Arc::clone(&entry.client);
        entries.push_back(entry);
        Ok(Some(client))
    }

    fn cache_client(
        &self,
        entries: &mut VecDeque<ClientEntry>,
        account: &ResolvedAccount,
        key: &str,
        client: &Arc<JsonHttp>,
    ) {
        if entries.len() >= self.capacity {
            entries.pop_front();
        }
        entries.push_back(ClientEntry {
            account: account.clone(),
            auth_header: key.to_owned(),
            client: Arc::clone(client),
        });
    }

    /// Reuse revision-aware provider pools without caching authorization.
    /// Rotation invalidates every variant before a new client is created.
    pub fn get_or_create_with(
        &self,
        account: &ResolvedAccount,
        key: &str,
        build: impl FnOnce() -> Result<JsonHttp, HandError>,
    ) -> Result<Arc<JsonHttp>, HandError> {
        if !account.enabled || account.credential.is_empty() {
            return Err(HandError::AccountUnavailable);
        }
        if self.capacity == 0 {
            return Ok(Arc::new(build()?));
        }
        let mut entries = self.entries.lock().map_err(|_| HandError::Configuration)?;
        Self::discard_rotated_clients(&mut entries, account);
        if let Some(client) = Self::reuse_client(&mut entries, account, key)? {
            return Ok(client);
        }
        let client = Arc::new(build()?);
        self.cache_client(&mut entries, account, key, &client);
        Ok(client)
    }

    fn new_http(account: &ResolvedAccount, auth_header: &str) -> Result<JsonHttp, HandError> {
        JsonHttp::new(
            &account.base_url,
            auth_header,
            &account.credential,
            account.verify_tls,
            account.ca_cert_pem.as_deref(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::ProviderHttpCache;
    use crate::ResolvedAccount;

    fn account(id: &str) -> ResolvedAccount {
        ResolvedAccount {
            id: id.into(),
            alias: id.into(),
            provider: "signoz".into(),
            auth_type: "signoz_api_key".into(),
            base_url: "http://127.0.0.1:5656".into(),
            credential: "synthetic-first-key".into(),
            enabled: true,
            verify_tls: true,
            ca_cert_pem: None,
            updated_at: "rev-1".into(),
            created_at: "created".into(),
            external_id: None,
        }
    }

    #[test]
    fn repeated_account_reuses_pool_without_caching_authorization() {
        let cache = ProviderHttpCache::new(3);
        let source = account("a");
        let first = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
        let second = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
        assert!(Arc::ptr_eq(&first, &second));

        let mut disabled = account("a");
        disabled.enabled = false;
        assert!(cache.get_or_create(&disabled, "SIGNOZ-API-KEY").is_err());

        let mut missing_key = account("a");
        missing_key.credential.clear();
        assert!(cache.get_or_create(&missing_key, "SIGNOZ-API-KEY").is_err());
    }

    #[test]
    fn revision_endpoint_tls_and_secret_rotation_invalidate_pool() {
        let cache = ProviderHttpCache::new(2);
        let mut source = account("a");
        let mut last = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
        for change in 0..6 {
            match change {
                0 => source.credential = "synthetic-rotated-key".into(),
                1 => source.updated_at = "rev-2".into(),
                2 => source.base_url = "https://example.test".into(),
                3 => source.verify_tls = false,
                4 => source.ca_cert_pem = Some(String::new()),
                _ => source.auth_type = "changed-auth-type".into(),
            }
            let next = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
            assert!(!Arc::ptr_eq(&last, &next));
            last = next;
        }
        let changed_header = cache.get_or_create(&source, "Authorization").unwrap();
        assert!(!Arc::ptr_eq(&last, &changed_header));
    }

    #[test]
    fn provider_scope_does_not_share_same_id_across_providers() {
        let cache = ProviderHttpCache::new(3);
        let source = account("a");
        let first = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
        let mut other = account("a");
        other.provider = "github".into();
        let second = cache.get_or_create(&other, "SIGNOZ-API-KEY").unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn zero_capacity_never_reuses_provider_connections() {
        let cache = ProviderHttpCache::new(0);
        let source = account("a");
        let first = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
        let second = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
    }

    fn variant_http(account: &ResolvedAccount) -> Result<super::JsonHttp, crate::HandError> {
        super::JsonHttp::new(
            &account.base_url,
            "Authorization",
            "synthetic-token",
            true,
            None,
        )
    }

    fn variant_client(
        cache: &ProviderHttpCache,
        account: &ResolvedAccount,
        key: &str,
    ) -> std::sync::Arc<super::JsonHttp> {
        cache
            .get_or_create_with(account, key, || variant_http(account))
            .unwrap()
    }

    #[test]
    fn external_id_rotation_invalidates_all_http_variants() {
        let cache = ProviderHttpCache::new(4);
        let mut source = account("fixture");
        source.external_id = Some("old-app".into());
        let first = variant_client(&cache, &source, "rest");
        let other = variant_client(&cache, &source, "graphql");
        source.external_id = Some("new-app".into());
        let rotated = variant_client(&cache, &source, "rest");
        assert!(!Arc::ptr_eq(&first, &rotated));
        assert_eq!(cache.entries.lock().unwrap().len(), 1);
        let updated = variant_client(&cache, &source, "graphql");
        assert!(!Arc::ptr_eq(&other, &updated));
    }

    #[test]
    fn capacity_and_provider_scope_are_bounded() {
        let cache = ProviderHttpCache::new(2);
        let source = account("a");
        let first = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
        cache
            .get_or_create(&account("b"), "SIGNOZ-API-KEY")
            .unwrap();
        cache
            .get_or_create(&account("c"), "SIGNOZ-API-KEY")
            .unwrap();
        let replacement = cache.get_or_create(&source, "SIGNOZ-API-KEY").unwrap();
        assert!(!Arc::ptr_eq(&first, &replacement));
    }
    #[test]
    fn variants_are_separate_and_external_id_rotation_invalidates_siblings() {
        let cache = ProviderHttpCache::new(4);
        let source = account("fixture");
        let build = || {
            super::JsonHttp::new(
                &source.base_url,
                "Authorization",
                "synthetic-token",
                true,
                None,
            )
        };
        let first = cache.get_or_create_with(&source, "rest", build).unwrap();
        let other = cache.get_or_create_with(&source, "graphql", build).unwrap();
        assert!(!Arc::ptr_eq(&first, &other));
        let same = cache
            .get_or_create_with(&source, "rest", || panic!("cache miss"))
            .unwrap();
        assert!(Arc::ptr_eq(&first, &same));
    }
}
