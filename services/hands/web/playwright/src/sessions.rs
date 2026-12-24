//! Explicit named sessions isolate upstream transport, tab selection and refs.
//! Group inventories are scoped to each upstream client, not all Chrome windows.
use crate::{
    external::{External, ExternalError, PolicyClient},
    mcp::adapter,
    session_policy::{BrowserLeasePolicy, Configuration, Rights, Session, Store, StoreError},
    settings::Settings,
    valkey_state::{StateError, ValkeyState},
};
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

    pub async fn set_lease_policy(
        &self,
        revision: i32,
        policy: BrowserLeasePolicy,
    ) -> Result<Configuration, SessionError> {
        let saved = self.store.set_lease_policy(revision, policy).await?;
        self.notify("policy", None, Some(saved.revision)).await;
        Ok(saved)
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
    async fn connection(&self, id: &str) -> Result<External, SessionError> {
        self.store.read().await?.session(id)?;
        let mut connections = self.connections.lock().await;
        Ok(connections
            .entry(id.to_owned())
            .or_insert_with(|| External::new(PolicyClient::named(self.store.clone())))
            .clone())
    }
    fn scoped_capabilities(session: &Session, mut capabilities: Value) -> Value {
        if let Some(common) = capabilities["common"].as_array_mut() {
            common.retain(|name| {
                name.as_str()
                    .is_some_and(|name| session.rights.allows(name, None))
            });
        }
        if let Some(advanced) = capabilities["advanced"].as_array_mut() {
            advanced.retain(|capability| {
                capability["operation"].as_str().is_some_and(|operation| {
                    session.rights.allows("browser_capability", Some(operation))
                })
            });
        }
        capabilities
    }

    fn session_status_fields(
        result: &mut Value,
        id: &str,
        session: &Session,
        lease: &BrowserLeasePolicy,
        pending: bool,
    ) {
        result["session_id"] = json!(id);
        result["mode"] = json!("external");
        result["connection_armed"] = json!(session.connection_armed);
        result["auto_connect"] = json!(session.auto_connect);
        result["managed_lease_policy"] = json!(lease);
        result["group_release_pending"] = json!(pending);
    }

    async fn apply_connection_hint(
        &self,
        id: &str,
        result: &mut Value,
    ) -> Result<(), SessionError> {
        if result["group_release_pending"] == true && result["connected"] != true {
            result["connection_state"] = json!("group_release_pending");
            result["next_action"] = json!(
                "The old Chrome group may remain after transport loss. Restore or explicitly release its ownership before starting a replacement connection."
            );
        } else if result["connected"] != true
            && result["connecting"] != true
            && let Some(runtime) = &self.runtime
        {
            let attempted = runtime.attempted(id).await?;
            Self::set_history_hint(result, attempted);
        }
        Ok(())
    }

    fn set_history_hint(result: &mut Value, attempted: bool) {
        if attempted {
            result["connection_state"] = json!("previous_group_may_exist");
            result["next_action"] = json!(
                "A previous Chrome group may exist; reuse it where the upstream supports resumption. Existing sessions may reconnect without another Briareus creation grant."
            );
        } else {
            result["connection_state"] = json!("connection_available");
            result["next_action"] = json!(
                "Call browser_connect with this session_id. Agent session creation consent is global and applies only when creating a session."
            );
        }
    }

    pub async fn status(&self, id: &str) -> Result<Value, SessionError> {
        let config = self.store.read().await?;
        let session = config.session(id)?;
        let external = self.connection(id).await?;
        let mut result = external.status().await?;
        let pending = self.release_pending.lock().await.contains(id);
        Self::session_status_fields(&mut result, id, session, &config.lease_policy, pending);
        self.apply_connection_hint(id, &mut result).await?;
        let capabilities = adapter::capabilities(&external.tools().await);
        result["capabilities"] = Self::scoped_capabilities(session, capabilities);
        Ok(result)
    }
    async fn operation_lock(&self, id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.operation_locks.lock().await;
        locks
            .entry(id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn transport_active(status: &Value) -> bool {
        status["connected"] == true || status["connecting"] == true
    }

    async fn assert_connect_admission(&self, id: &str, status: &Value) -> Result<(), SessionError> {
        if Self::transport_active(status) {
            return Ok(());
        }
        // A lost transport is not proof that its Chrome group was released.
        if self.release_pending.lock().await.contains(id) {
            return Err(ExternalError::ManualRecoveryRequired.into());
        }
        if self.runtime.is_some() && self.store.read().await?.external_mcp_url.is_empty() {
            return Err(ExternalError::Configuration.into());
        }
        Ok(())
    }

    async fn report_prior_approval(&self, id: &str) -> Result<(), SessionError> {
        let Some(runtime) = &self.runtime else {
            return Ok(());
        };
        crate::flow::step("valkey.history", "start", "read_previous_attempt");
        let previous = runtime.attempted(id).await?;
        let detail = if previous {
            "prior_approval_may_exist"
        } else {
            "no_prior_record"
        };
        crate::flow::step("valkey.history", "success", detail);
        Ok(())
    }

    async fn persist_connect_attempt(&self, id: &str) -> Result<(), SessionError> {
        self.report_prior_approval(id).await?;
        // Reconnecting an existing session is separate from global creation consent.
        crate::flow::step(
            "managed.authorization",
            "success",
            "existing_session_authorized",
        );
        if let Some(runtime) = &self.runtime {
            runtime.mark_attempt(id).await?;
            crate::flow::step(
                "valkey.history",
                "success",
                "attempt_persisted_before_network",
            );
        }
        Ok(())
    }

    async fn finish_connect(&self, id: &str, external: &External) -> Result<Value, SessionError> {
        let mut result = external.connect().await?;
        self.lease_activity
            .lock()
            .await
            .insert(id.to_owned(), Instant::now());
        self.release_pending.lock().await.remove(id);
        result["session_id"] = json!(id);
        self.notify("connection", Some(id), None).await;
        crate::flow::step("managed.connect", "complete", "upstream_status_returned");
        Ok(result)
    }

    pub async fn connect(&self, id: &str) -> Result<Value, SessionError> {
        crate::flow::step("managed.connect", "start", "serialized_policy_check");
        let operation_lock = self.operation_lock(id).await;
        let _guard = operation_lock.lock().await;
        let external = self.connection(id).await?;
        let status = external.status().await?;
        self.assert_connect_admission(id, &status).await?;
        if Self::transport_active(&status) {
            crate::flow::step("managed.connect", "reuse", "existing_upstream_client");
        } else {
            // Reserve a durable history record before any possible Chrome grant.
            self.persist_connect_attempt(id).await?;
        }
        self.finish_connect(id, &external).await
    }
    pub async fn disconnect(&self, id: &str) -> Result<Value, SessionError> {
        let operation_lock = self.operation_lock(id).await;
        let _guard = operation_lock.lock().await;
        let external = self.connection(id).await?;
        let mut result = external.disconnect().await?;
        self.lease_activity.lock().await.remove(id);
        result["session_id"] = json!(id);
        self.notify("connection", Some(id), None).await;
        Ok(result)
    }
    pub async fn delete(&self, id: &str, revision: i32) -> Result<(), SessionError> {
        let operation_lock = self.operation_lock(id).await;
        let _guard = operation_lock.lock().await;
        self.store.delete_session(id, revision).await?;
        self.notify("deleted", Some(id), None).await;
        self.lease_activity.lock().await.remove(id);
        self.release_pending.lock().await.remove(id);
        let existing = self.connections.lock().await.remove(id);
        if let Some(connection) = existing {
            // Deletion is durable even if an upstream disconnect fails.
            // Never close Chrome user tabs as a cleanup side effect.
            let _ = connection.disconnect().await;
        }
        self.operation_locks.lock().await.remove(id);
        Ok(())
    }
    async fn listed_history_hint(&self, id: &str, status: &mut Value) -> Result<(), SessionError> {
        if status["connected"] == true || status["connection_state"] == "mcp_initialize" {
            return Ok(());
        }
        let Some(runtime) = &self.runtime else {
            return Ok(());
        };
        let attempted = runtime.attempted(id).await?;
        status["connection_state"] = json!(if attempted {
            "previous_group_may_exist"
        } else {
            "connection_available"
        });
        Ok(())
    }

    async fn listed_connection_status(
        &self,
        id: &str,
        external: Option<&External>,
    ) -> Result<Value, SessionError> {
        let mut status = if let Some(external) = external {
            let value = external.status().await?;
            json!({"connected":value["connected"],"ready":value["browser_ready"],
                "connection_state":value["connection_state"]})
        } else {
            json!({"connected":false,"ready":false,"connection_state":"not_connected"})
        };
        self.listed_history_hint(id, &mut status).await?;
        status["group_release_pending"] = json!(self.release_pending.lock().await.contains(id));
        Ok(status)
    }

    async fn listed_session(
        &self,
        session: &Session,
        connections: &HashMap<String, External>,
    ) -> Result<Value, SessionError> {
        let status = self
            .listed_connection_status(&session.id, connections.get(&session.id))
            .await?;
        Ok(json!({
            "session_id":session.id,"label":session.label,"rights":session.rights,
            "connection_armed":session.connection_armed,
            "auto_connect":session.auto_connect,"status":status
        }))
    }

    pub async fn list(&self) -> Result<Value, SessionError> {
        let config = self.store.read().await?;
        let connections = self.connections.lock().await.clone();
        let mut sessions = Vec::new();
        for session in &config.sessions {
            sessions.push(self.listed_session(session, &connections).await?);
        }
        Ok(json!({
            "sessions":sessions,"count":sessions.len(),
            "default_backend":"internal","managed_lease_policy":config.lease_policy
        }))
    }
    fn require_tool_rights(
        session: &Session,
        name: &str,
        args: &Value,
    ) -> Result<(), SessionError> {
        let page = args
            .get("page_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let rights = session.effective(page);
        if !rights.allows(name, args.get("operation").and_then(Value::as_str)) {
            return Err(SessionError::Denied);
        }
        Ok(())
    }

    async fn ready_external(&self, id: &str) -> Result<External, SessionError> {
        let external = self.connection(id).await?;
        // Never clear an unresolved group barrier after a failed tool call.
        let transport = external.status().await?;
        if transport["connected"] != true || transport["browser_ready"] != true {
            let error = if self.release_pending.lock().await.contains(id) {
                ExternalError::ManualRecoveryRequired
            } else {
                ExternalError::Disconnected
            };
            return Err(error.into());
        }
        Ok(external)
    }

    fn named_open_arguments(name: &str, mut args: Value) -> Value {
        if name == "browser_open"
            && args
                .get("page_id")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            // The new tab belongs to this explicitly selected named session.
            args["new_tab"] = json!(true);
        }
        args
    }

    async fn relay_admitted(
        &self,
        request: ManagedInvocation<'_>,
    ) -> Result<CallToolResult, SessionError> {
        let id = request.id;
        // Only a fully admitted operation may renew the session lease.
        self.lease_activity
            .lock()
            .await
            .insert(id.to_owned(), Instant::now());
        self.release_pending.lock().await.remove(id);
        let result = request.dispatch().await;
        // Preserve the lease even if the upstream result became uncertain.
        self.lease_activity
            .lock()
            .await
            .insert(id.to_owned(), Instant::now());
        Ok(result?)
    }

    fn caller_reply(
        id: &str,
        session: &Session,
        name: &str,
        reply: CallToolResult,
    ) -> Result<CallToolResult, SessionError> {
        if name == "browser_pages" {
            Self::filter_authorized_pages(id, session, reply)
        } else {
            Ok(reply)
        }
    }

    pub async fn call(
        &self,
        id: &str,
        name: &str,
        args: Value,
        settings: &Settings,
    ) -> Result<CallToolResult, SessionError> {
        let operation_lock = self.operation_lock(id).await;
        let _operation_guard = operation_lock.lock().await;
        let config = self.store.read().await?;
        let session = config.session(id)?;
        Self::require_tool_rights(session, name, &args)?;
        let external = self.ready_external(id).await?;
        // Stale tab overrides freeze the whole session, not only that page.
        let inventory = Self::guarded_inventory(session, &external, settings).await?;
        let request = ManagedInvocation {
            id,
            name,
            args: Self::named_open_arguments(name, args),
            settings,
            external: &external,
            guarded_inventory: inventory,
        };
        let reply = self.relay_admitted(request).await?;
        Self::caller_reply(id, session, name, reply)
    }

    fn filter_authorized_pages(
        id: &str,
        session: &Session,
        reply: CallToolResult,
    ) -> Result<CallToolResult, SessionError> {
        let mut inventory = reply
            .structured_content
            .ok_or(ExternalError::InvalidReply)?;
        let pages = inventory["pages"]
            .as_array_mut()
            .ok_or(ExternalError::InvalidReply)?;
        pages.retain(|page| {
            page["page_id"]
                .as_str()
                .is_some_and(|id| session.effective(Some(id)).read)
        });
        inventory["count"] = json!(pages.len());
        inventory["session_id"] = json!(id);
        Ok(CallToolResult::structured(inventory))
    }

    fn stale_tab_rules(
        session: &Session,
        inventory: &CallToolResult,
    ) -> Result<bool, SessionError> {
        let pages = inventory
            .structured_content
            .as_ref()
            .and_then(|value| value["pages"].as_array())
            .ok_or(ExternalError::InvalidReply)?;
        Ok(session.tabs.iter().any(|tab| {
            !pages
                .iter()
                .any(|page| page["page_id"] == tab.page_id && page["addressable"] == true)
        }))
    }

    async fn guarded_inventory(
        session: &Session,
        external: &External,
        settings: &Settings,
    ) -> Result<Option<CallToolResult>, SessionError> {
        if session.tabs.is_empty() {
            return Ok(None);
        }
        // A missing restricted tab freezes the whole session, including new tabs.
        let inventory = external
            .unified_call("browser_pages", json!({}), settings)
            .await?;
        if Self::stale_tab_rules(session, &inventory)? {
            return Err(SessionError::TabIdentityChanged);
        }
        Ok(Some(inventory))
    }

    /// Reconcile external browser leases using the operator's current stored
    /// duration. One tick does not assume the provider can ungroup Chrome tabs:
    /// without an acknowledged release, the transport is deliberately retained.
    pub async fn reap_idle(&self) -> Result<(), SessionError> {
        self.reap_idle_at(Instant::now()).await
    }

    async fn reap_idle_at(&self, current: Instant) -> Result<(), SessionError> {
        let config = self.store.read().await?;
        if !config.lease_policy.idle_close_enabled {
            self.release_pending.lock().await.clear();
            return Ok(());
        }
        let timeout = Duration::from_secs(config.lease_policy.idle_timeout_seconds);
        let connections = self.connections.lock().await.clone();
        let known_ids: HashSet<_> = config.sessions.iter().map(|s| s.id.clone()).collect();
        for (id, external) in connections {
            if known_ids.contains(&id) {
                self.reap_idle_connection(&id, &external, current, timeout)
                    .await?;
            }
        }
        Ok(())
    }

    async fn lease_expired(&self, id: &str, current: Instant, timeout: Duration) -> bool {
        self.lease_activity
            .lock()
            .await
            .get(id)
            .is_some_and(|last| {
                current
                    .checked_duration_since(*last)
                    .is_some_and(|age| age >= timeout)
            })
    }

    async fn reap_idle_connection(
        &self,
        id: &str,
        external: &External,
        current: Instant,
        timeout: Duration,
    ) -> Result<(), SessionError> {
        let lock = self.operation_lock(id).await;
        let Ok(_active) = lock.try_lock() else {
            return Ok(()); // Never interrupt a live agent operation.
        };
        if !self.lease_expired(id, current, timeout).await {
            self.release_pending.lock().await.remove(id);
            return Ok(());
        }
        if self.release_pending.lock().await.contains(id) {
            return Ok(());
        }
        self.release_expired_group(id, external).await
    }

    async fn confirm_group_release(
        &self,
        id: &str,
        external: &External,
    ) -> Result<(), SessionError> {
        external.disconnect().await?;
        self.lease_activity.lock().await.remove(id);
        self.release_pending.lock().await.remove(id);
        self.notify("connection", Some(id), None).await;
        Ok(())
    }

    async fn flag_unreleased_group(&self, id: &str) {
        let inserted = self.release_pending.lock().await.insert(id.to_owned());
        if inserted {
            self.notify("connection", Some(id), None).await;
        }
    }

    async fn release_expired_group(
        &self,
        id: &str,
        external: &External,
    ) -> Result<(), SessionError> {
        let status = external.status().await?;
        if status["connecting"] == true {
            return Ok(());
        }
        // Ordinary disconnect leaves gray groups; require a positive,
        // tab-preserving upstream release acknowledgement.
        if status["connected"] == true && matches!(external.release_owned_group().await, Ok(true)) {
            self.confirm_group_release(id, external).await
        } else {
            self.flag_unreleased_group(id).await;
            Ok(())
        }
    }

    pub async fn managed_pages(
        &self,
        id: &str,
        settings: &Settings,
    ) -> Result<Value, SessionError> {
        // Administrators must be able to inspect tab IDs even when an agent's
        // read grant is disabled, so they can edit or restore tab rules.
        let external = self.connection(id).await?;
        let result = external
            .unified_call("browser_pages", json!({}), settings)
            .await?;
        Ok(result
            .structured_content
            .unwrap_or_else(|| json!({"count":0,"pages":[]})))
    }
}

#[cfg(test)]
mod lease_tests {
    use super::*;
    use axum::Router;
    use briareus_hand_core::ServiceIdentity;
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use rmcp::{
        ErrorData, ServerHandler,
        model::*,
        service::{RequestContext, RoleServer},
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct Upstream {
        supports_release: bool,
        releases: Arc<AtomicUsize>,
    }
    impl ServerHandler for Upstream {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
                .with_server_info(Implementation::new("lease-fixture", "1"))
        }
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> std::result::Result<ListToolsResult, ErrorData> {
            let mut tools = vec![
                serde_json::from_value(
                    json!({"name":"browser_tabs","inputSchema":{"type":"object"}}),
                )
                .unwrap(),
            ];
            if self.supports_release {
                tools.push(serde_json::from_value(json!({
                    "name":"browser_release_group","inputSchema":{"type":"object","additionalProperties":false}
                })).unwrap());
            }
            Ok(ListToolsResult::with_all_items(tools))
        }
        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> std::result::Result<CallToolResponse, ErrorData> {
            let reply = match request.name.as_ref() {
                "browser_tabs" => CallToolResult::success(vec![ContentBlock::text(
                    "### Result\n- 0: (current) [Lease](https://lease.fixture/)".to_owned(),
                )]),
                "browser_release_group" if self.supports_release => {
                    self.releases.fetch_add(1, Ordering::SeqCst);
                    CallToolResult::structured(json!({"released":true,"preserved_tabs":true}))
                }
                _ => return Err(ErrorData::invalid_params("unsupported", None)),
            };
            Ok(CallToolResponse::Complete(reply))
        }
    }

    async fn policy_pool(uri: String) -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(":memory:"))
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        let config = Configuration {
            agent_session_creation_enabled: true,
            external_mcp_url: uri,
            ..Configuration::default()
        };
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&config).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    async fn fixture(supports_release: bool) -> (Sessions, Upstream, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
        let provider = Upstream {
            supports_release,
            releases: Arc::new(AtomicUsize::new(0)),
        };
        let router: Router = private_mcp_router(
            provider.clone(),
            ServiceIdentity::new("playwright", "Lease Fixture", "web").unwrap(),
            "fixture".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let store = Store::Sqlite(policy_pool(uri).await);
        (Sessions::new(store), provider, task)
    }

    fn fixture_deadlines() -> crate::lifecycle::Deadlines {
        crate::lifecycle::Deadlines {
            connect: Duration::from_secs(3),
            startup: Duration::from_secs(4),
            reconnect_backoff: Duration::from_secs(10),
        }
    }

    fn dummy_settings(root: &std::path::Path) -> Settings {
        Settings {
            cdp_url: "http://127.0.0.1:9222".into(),
            endpoint: crate::cdp::Endpoint::parse("http://127.0.0.1:9222").unwrap(),
            control_url: "http://127.0.0.1:9001/RPC2".into(),
            control_token: "fixture".into(),
            workspace: root.into(),
            profile_dir: root.join("profile"),
            transfer_dir: root.join("transfers"),
            executable_path: "/usr/bin/chromium".into(),
            timezone: "UTC".into(),
            timeout: Duration::from_secs(3),
            click_timeout: Duration::from_secs(3),
            deadlines: fixture_deadlines(),
            developer_sync_timeout: Duration::from_secs(2),
            idle_cleanup_interval: Duration::from_secs(10),
            max_snapshot_text_chars: 4000,
            max_snapshot_elements: 50,
        }
    }

    async fn connected(sessions: &Sessions, id: &str) {
        sessions.connect(id).await.unwrap();
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let state = sessions.status(id).await.unwrap();
                if state["connecting"] == false {
                    assert_eq!(state["browser_ready"], true, "{state}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn mark_lease_expired(sessions: &Sessions, id: &str) {
        sessions
            .lease_activity
            .lock()
            .await
            .insert(id.to_owned(), Instant::now() - Duration::from_secs(3600));
    }

    async fn expire_lease(sessions: &Sessions, id: &str) {
        mark_lease_expired(sessions, id).await;
        sessions.reap_idle_at(Instant::now()).await.unwrap();
    }

    async fn extend_lease_and_retain_transport(sessions: &Sessions, id: &str) {
        let current = sessions.configuration().await.unwrap();
        sessions
            .set_lease_policy(
                current.revision,
                BrowserLeasePolicy {
                    idle_timeout_seconds: 7200,
                    ..current.lease_policy
                },
            )
            .await
            .unwrap();
        sessions.reap_idle_at(Instant::now()).await.unwrap();
        let status = sessions.status(id).await.unwrap();
        assert_eq!(status["group_release_pending"], false);
        assert_eq!(status["session_connect_count"], 1);
        assert_eq!(status["managed_lease_policy"]["idle_timeout_seconds"], 7200);
    }

    async fn assert_direct_call_fenced(sessions: &Sessions, id: &str) {
        let dir = tempfile::tempdir().unwrap();
        let reply = sessions
            .call(id, "browser_pages", json!({}), &dummy_settings(dir.path()))
            .await;
        assert!(
            matches!(
                reply,
                Err(SessionError::Browser(ExternalError::ManualRecoveryRequired))
            ),
            "a direct browser call cannot clear the unresolved group barrier"
        );
    }

    async fn assert_retained_group(sessions: &Sessions, id: &str, provider: &Upstream) {
        let status = sessions.status(id).await.unwrap();
        assert_eq!(
            status["connected"], true,
            "never leave a gray group by guessing"
        );
        assert_eq!(status["group_release_pending"], true);
        assert_eq!(provider.releases.load(Ordering::SeqCst), 0);
    }

    async fn assert_release_barrier(sessions: &Sessions, id: &str) {
        assert_direct_call_fenced(sessions, id).await;
        assert_eq!(
            sessions.status(id).await.unwrap()["group_release_pending"],
            true
        );
        assert!(
            matches!(
                sessions.connect(id).await,
                Err(SessionError::Browser(ExternalError::ManualRecoveryRequired))
            ),
            "never create a replacement Chrome group while ownership is unresolved"
        );
    }

    #[tokio::test]
    async fn idle_without_confirmed_ungroup_retains_live_mcp_transport() {
        let (sessions, provider, task) = fixture(false).await;
        let session = sessions.create("agent work".into(), None).await.unwrap();
        connected(&sessions, &session.id).await;
        assert_eq!(
            sessions.status(&session.id).await.unwrap()["session_connect_count"],
            1
        );
        expire_lease(&sessions, &session.id).await;
        assert_retained_group(&sessions, &session.id, &provider).await;
        // A longer owner lease clears the pending release without replacement.
        extend_lease_and_retain_transport(&sessions, &session.id).await;
        sessions.connect(&session.id).await.unwrap();
        assert_eq!(
            sessions.status(&session.id).await.unwrap()["session_connect_count"],
            1
        );
        task.abort();
    }

    #[tokio::test]
    async fn lost_transport_with_unreleased_group_rejects_replacement_connection() {
        let (sessions, _, task) = fixture(false).await;
        let session = sessions.create("agent".into(), None).await.unwrap();
        connected(&sessions, &session.id).await;
        sessions
            .connection(&session.id)
            .await
            .unwrap()
            .disconnect()
            .await
            .unwrap();
        expire_lease(&sessions, &session.id).await;
        let status = sessions.status(&session.id).await.unwrap();
        assert_eq!(status["group_release_pending"], true);
        assert_eq!(status["connection_state"], "group_release_pending");
        assert_release_barrier(&sessions, &session.id).await;
        task.abort();
    }

    async fn assert_successful_release(sessions: &Sessions, id: &str, provider: &Upstream) {
        sessions.reap_idle_at(Instant::now()).await.unwrap();
        assert_eq!(provider.releases.load(Ordering::SeqCst), 1);
        let status = sessions.status(id).await.unwrap();
        assert_eq!(status["connected"], false);
        assert_eq!(status["group_release_pending"], false);
        assert!(
            sessions.configuration().await.unwrap().session(id).is_ok(),
            "browser lease closure preserves the managed session metadata"
        );
    }

    #[tokio::test]
    async fn idle_release_requires_acknowledged_group_ungroup_and_preserved_tabs() {
        let (sessions, provider, task) = fixture(true).await;
        let session = sessions.create("other agent".into(), None).await.unwrap();
        connected(&sessions, &session.id).await;
        mark_lease_expired(&sessions, &session.id).await;
        // Hold the agent operation lock before the first cleanup attempt.
        let lock = sessions.operation_lock(&session.id).await;
        let busy = lock.lock().await;
        sessions.reap_idle_at(Instant::now()).await.unwrap();
        assert_eq!(provider.releases.load(Ordering::SeqCst), 0);
        drop(busy);
        assert_successful_release(&sessions, &session.id, &provider).await;
        task.abort();
    }
}
