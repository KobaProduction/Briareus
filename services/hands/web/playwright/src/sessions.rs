//! Explicit named sessions isolate upstream transport, tab selection and refs.
//! Group inventories are scoped to each upstream client, not all Chrome windows.
use crate::{
    external::{External, ExternalError, PolicyClient},
    mcp::adapter,
    session_policy::{BrowserLeasePolicy, Configuration, Rights, Session, Store, StoreError},
    settings::Settings,
    valkey_state::{StateError, ValkeyState},
};
use briareus_scheduler::{Activity, Outcome, now};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

type SessionLockMap = Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>;

#[derive(Clone)]
pub struct Sessions {
    store: Store,
    connections: Arc<Mutex<HashMap<String, External>>>,
    // Serialize the inventory/policy preflight with the corresponding action
    // for all agents intentionally sharing a managed session.
    operation_locks: SessionLockMap,
    runtime: Option<ValkeyState>,
    lease_activity: Arc<Mutex<HashMap<String, Instant>>>,
    pub activity: Activity,
    lease_seconds: Arc<std::sync::Mutex<(i32, u64)>>,
    reconcile_lease: Arc<tokio::sync::Notify>,
    release_pending: Arc<Mutex<HashSet<String>>>,
}
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Policy(#[from] StoreError),
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Browser(#[from] ExternalError),
    #[error("browser action is not permitted by the current session or tab policy")]
    Denied,
    #[error("tab identity changed; administrator must rebind or remove its permissions")]
    TabIdentityChanged,
}
struct ManagedInvocation<'a> {
    id: &'a str,
    name: &'a str,
    args: Value,
    settings: &'a Settings,
    external: &'a External,
    guarded_inventory: Option<CallToolResult>,
}

impl ManagedInvocation<'_> {
    async fn dispatch(self) -> Result<CallToolResult, ExternalError> {
        if self.name == "browser_pages"
            && let Some(inventory) = self.guarded_inventory
        {
            return Ok(inventory);
        }
        self.external
            .unified_call(self.name, self.args, self.settings)
            .await
    }
}

impl Sessions {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            connections: Arc::new(Mutex::new(HashMap::new())),
            operation_locks: Arc::new(Mutex::new(HashMap::new())),
            runtime: None,
            lease_activity: Arc::new(Mutex::new(HashMap::new())),
            activity: Activity::default(),
            lease_seconds: Arc::default(),
            reconcile_lease: Arc::default(),
            release_pending: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn with_runtime(mut self, runtime: ValkeyState) -> Self {
        self.runtime = Some(runtime);
        self
    }

    pub fn runtime(&self) -> Option<&ValkeyState> {
        self.runtime.as_ref()
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub async fn configuration(&self) -> Result<Configuration, SessionError> {
        Ok(self.store.read().await?)
    }

    async fn notify(&self, kind: &'static str, id: Option<&str>, revision: Option<i32>) {
        if let Some(runtime) = &self.runtime {
            let rev = match revision {
                Some(value) => value,
                None => match self.store.read().await {
                    Ok(config) => config.revision,
                    Err(_) => return,
                },
            };
            // Notification failures cannot roll back a committed PostgreSQL mutation.
            // On websocket resubscribe the UI reads an authoritative snapshot.
            let _ = runtime.publish_session_change(kind, rev, id).await;
        }
    }

    pub async fn replace_prompt(&self, prompt: String) -> Result<Configuration, SessionError> {
        let saved = self.store.replace_prompt(prompt).await?;
        self.notify("policy", None, Some(saved.revision)).await;
        Ok(saved)
    }

    pub async fn replace_configuration(
        &self,
        next: Configuration,
    ) -> Result<Configuration, SessionError> {
        let current = self.store.read().await?;
        // Generic settings updates may edit guidance/endpoint, not bypass agent
        // creation admission or create/delete sessions outside its owner methods.
        if next.agent_session_creation_enabled != current.agent_session_creation_enabled
            || next.creation_window_until != current.creation_window_until
            || next.lease_policy != current.lease_policy
            || next.sessions != current.sessions
        {
            return Err(StoreError::Invalid.into());
        }
        let saved = self.store.replace(next).await?;
        self.notify("policy", None, Some(saved.revision)).await;
        Ok(saved)
    }

    pub async fn set_creation_enabled(
        &self,
        revision: i32,
        enabled: bool,
    ) -> Result<Configuration, SessionError> {
        let saved = self.store.set_creation_enabled(revision, enabled).await?;
        self.notify("admission", None, Some(saved.revision)).await;
        Ok(saved)
    }

    pub async fn set_creation_window(
        &self,
        revision: i32,
        enabled: bool,
    ) -> Result<Configuration, SessionError> {
        let saved = self
            .store
            .set_creation_window(revision, enabled, chrono::Utc::now().timestamp())
            .await?;
        self.notify("admission", None, Some(saved.revision)).await;
        Ok(saved)
    }

    async fn save_lease_policy(
        &self,
        revision: i32,
        policy: BrowserLeasePolicy,
    ) -> Result<Configuration, StoreError> {
        let saved = self.store.set_lease_policy(revision, policy).await;
        match &saved {
            Ok(config) => self.publish_policy(config).await,
            // A lost COMMIT response may still mean the policy changed.
            Err(StoreError::Unavailable) => self.reconcile_lease.notify_one(),
            Err(_) => {}
        }
        saved
    }

    async fn publish_policy(&self, data: &Configuration) {
        self.apply_deadlines(data).await;
        if let Some(runtime) = &self.runtime
            && runtime
                .publish_session_change("policy", data.revision, None)
                .await
                .is_err()
        {
            self.reconcile_lease.notify_one();
        }
    }

    pub async fn set_lease_policy(
        &self,
        revision: i32,
        policy: BrowserLeasePolicy,
    ) -> Result<Configuration, SessionError> {
        let owner = self.clone();
        tokio::spawn(async move { owner.save_lease_policy(revision, policy).await })
            .await
            .map_err(|_| StoreError::Unavailable)?
            .map_err(SessionError::from)
    }

    pub async fn update_session(
        &self,
        id: &str,
        revision: i32,
        updated: Session,
    ) -> Result<Session, SessionError> {
        let saved = self.store.update_session(id, revision, updated).await?;
        self.notify("updated", Some(id), None).await;
        Ok(saved)
    }

    pub async fn create(
        &self,
        label: String,
        rights: Option<Rights>,
    ) -> Result<Session, SessionError> {
        self.create_approved(label, rights, false).await
    }

    pub async fn create_approved(
        &self,
        label: String,
        rights: Option<Rights>,
        elicited: bool,
    ) -> Result<Session, SessionError> {
        let session = self
            .store
            .create_session_admitted(label, rights, elicited)
            .await?;
        self.notify("created", Some(&session.id), None).await;
        Ok(session)
    }
}

mod connections;
mod leases;
mod routing;

#[cfg(test)]
mod lease_tests;
