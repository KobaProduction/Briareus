//! Explicit named sessions isolate upstream transport, tab selection and refs.
//! Group inventories are scoped to each upstream client, not all Chrome windows.
use crate::{
    external::{External, ExternalError, PolicyClient},
    mcp::adapter,
    session_policy::{Configuration, Rights, Session, Store, StoreError},
    settings::Settings,
    valkey_state::{StateError, ValkeyState},
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct Sessions {
    store: Store,
    connections: Arc<Mutex<HashMap<String, External>>>,
    // Serialize the inventory/policy preflight with the corresponding action
    // for all agents intentionally sharing a managed session.
    operation_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    runtime: Option<ValkeyState>,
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
impl Sessions {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            connections: Arc::new(Mutex::new(HashMap::new())),
            operation_locks: Arc::new(Mutex::new(HashMap::new())),
            runtime: None,
        }
    }
    pub fn with_runtime(mut self, runtime: ValkeyState) -> Self {
        self.runtime = Some(runtime);
        self
    }
    pub fn store(&self) -> &Store {
        &self.store
    }
    pub async fn configuration(&self) -> Result<Configuration, SessionError> {
        Ok(self.store.read().await?)
    }
    pub async fn create(
        &self,
        label: String,
        rights: Option<Rights>,
    ) -> Result<Session, SessionError> {
        Ok(self.store.create_session(label, rights).await?)
    }
    async fn connection(&self, id: &str) -> Result<External, SessionError> {
        self.store.read().await?.session(id)?;
        let mut connections = self.connections.lock().await;
        Ok(connections
            .entry(id.to_owned())
            .or_insert_with(|| External::new(PolicyClient::managed(self.store.clone())))
            .clone())
    }
    pub async fn status(&self, id: &str) -> Result<Value, SessionError> {
        let config = self.store.read().await?;
        let session = config.session(id)?;
        let external = self.connection(id).await?;
        let mut result = external.status().await?;
        result["session_id"] = json!(id);
        result["mode"] = json!("external");
        result["connection_armed"] = json!(session.connection_armed);
        result["auto_connect"] = json!(session.auto_connect);
        if result["connected"] != true
            && result["connecting"] != true
            && let Some(runtime) = &self.runtime
        {
            if session.auto_connect {
                result["connection_state"] = json!("automatic_connection_available");
                result["next_action"] = json!(
                    "Call browser_connect with this session_id. An extension token may be needed for browser-side automatic approval."
                );
            } else if runtime.attempted(id).await? && !session.connection_armed {
                result["connection_state"] = json!("manual_recovery_required");
                result["next_action"] = json!(
                    "The previous Chrome group may still exist. No new MCP session is permitted without a deliberate operator approval. Reuse an existing group where upstream supports resumption."
                );
            } else if !session.connection_armed {
                result["connection_state"] = json!("operator_approval_required");
                result["next_action"] = json!(
                    "Ask the administrator to arm a single new connection attempt in Control Panel. Do not create another group automatically."
                );
            } else {
                result["connection_state"] = json!("approval_armed");
            }
        }
        let mut capabilities = adapter::capabilities(&external.tools().await);
        if let Some(common) = capabilities["common"].as_array_mut() {
            common.retain(|name| {
                name.as_str()
                    .is_some_and(|name| session.rights.allows(name, None))
            });
        }
        if let Some(advanced) = capabilities["advanced"].as_array_mut() {
            advanced.retain(|cap| {
                cap["operation"]
                    .as_str()
                    .is_some_and(|op| session.rights.allows("browser_capability", Some(op)))
            });
        }
        result["capabilities"] = capabilities;
        Ok(result)
    }
    pub async fn connect(&self, id: &str) -> Result<Value, SessionError> {
        crate::flow::step("managed.connect", "start", "serialized_policy_check");
        let operation_lock = {
            let mut locks = self.operation_locks.lock().await;
            locks
                .entry(id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = operation_lock.lock().await;
        let external = self.connection(id).await?;
        let status = external.status().await?;
        if status["connected"] != true
            && status["connecting"] != true
            && self.runtime.is_some()
            && self.store.read().await?.external_mcp_url.is_empty()
        {
            return Err(SessionError::Browser(ExternalError::Configuration));
        }
        if status["connected"] == true || status["connecting"] == true {
            crate::flow::step("managed.connect", "reuse", "existing_upstream_client");
        } else {
            if let Some(runtime) = &self.runtime {
                crate::flow::step("valkey.history", "start", "read_previous_attempt");
                let previous = runtime.attempted(id).await?;
                crate::flow::step(
                    "valkey.history",
                    "success",
                    if previous {
                        "prior_approval_may_exist"
                    } else {
                        "no_prior_record"
                    },
                );
            }
            // Automatic sessions need no additional administrative arm.
            // Manual sessions consume a one-shot approval before attempting Chrome.
            let auto = self.store.read().await?.session(id)?.auto_connect;
            self.store.consume_connect_arm(id).await?;
            crate::flow::step(
                "managed.authorization",
                "success",
                if auto {
                    "auto_connect_enabled"
                } else {
                    "one_shot_arm_consumed"
                },
            );
            if let Some(runtime) = &self.runtime {
                runtime.mark_attempt(id).await?;
                crate::flow::step(
                    "valkey.history",
                    "success",
                    "attempt_persisted_before_network",
                );
            }
        }
        let mut result = external.connect().await?;
        result["session_id"] = json!(id);
        crate::flow::step("managed.connect", "complete", "upstream_status_returned");
        Ok(result)
    }
    pub async fn disconnect(&self, id: &str) -> Result<Value, SessionError> {
        let external = self.connection(id).await?;
        let mut result = external.disconnect().await?;
        result["session_id"] = json!(id);
        Ok(result)
    }
    pub async fn delete(&self, id: &str, revision: i32) -> Result<(), SessionError> {
        let operation_lock = {
            let mut locks = self.operation_locks.lock().await;
            locks
                .entry(id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = operation_lock.lock().await;
        self.store.delete_session(id, revision).await?;
        let existing = self.connections.lock().await.remove(id);
        if let Some(connection) = existing {
            // Deletion is durable even if an upstream disconnect fails.
            // Never close Chrome user tabs as a cleanup side effect.
            let _ = connection.disconnect().await;
        }
        self.operation_locks.lock().await.remove(id);
        Ok(())
    }
    pub async fn list(&self) -> Result<Value, SessionError> {
        let config = self.store.read().await?;
        let connections = self.connections.lock().await.clone();
        let mut sessions = Vec::new();
        for session in &config.sessions {
            let mut status = if let Some(external) = connections.get(&session.id) {
                let value = external.status().await?;
                json!({"connected":value["connected"],"ready":value["browser_ready"],"connection_state":value["connection_state"]})
            } else {
                json!({"connected":false,"ready":false,"connection_state":"not_connected"})
            };
            if status["connected"] != true
                && status["connection_state"] != "mcp_initialize"
                && let Some(runtime) = &self.runtime
            {
                let attempted = runtime.attempted(&session.id).await?;
                status["connection_state"] = json!(if session.auto_connect {
                    "automatic_connection_available"
                } else if session.connection_armed {
                    "approval_armed"
                } else if attempted {
                    "manual_recovery_required"
                } else {
                    "operator_approval_required"
                });
            }
            sessions.push(json!({"session_id":session.id,"label":session.label,"rights":session.rights,"connection_armed":session.connection_armed,"auto_connect":session.auto_connect,"status":status}));
        }
        Ok(json!({"sessions":sessions,"count":sessions.len(),"default_backend":"internal"}))
    }
    pub async fn call(
        &self,
        id: &str,
        name: &str,
        args: Value,
        settings: &Settings,
    ) -> Result<CallToolResult, SessionError> {
        let operation_lock = {
            let mut locks = self.operation_locks.lock().await;
            locks
                .entry(id.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _operation_guard = operation_lock.lock().await;
        let config = self.store.read().await?;
        let session = config.session(id)?;
        let page = args
            .get("page_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let rights: Rights = session.effective(page);
        if !rights.allows(name, args.get("operation").and_then(Value::as_str)) {
            return Err(SessionError::Denied);
        }
        let external = self.connection(id).await?;

        // The official Chrome extension exposes no durable tab ID. If an
        // administrator's per-tab handle disappears (external navigation,
        // tab replacement, restart or ambiguity), never silently apply the
        // broader session grant to a newly discovered page. Freeze all
        // agent operations in this named session until the administrator
        // inspects the full inventory and rebinds/removes the stale override.
        // This is checked even when an agent requests a different page or a
        // new tab: either could otherwise be the formerly restricted tab.
        let guarded_inventory = if session.tabs.is_empty() {
            None
        } else {
            let inventory = external
                .unified_call("browser_pages", json!({}), settings)
                .await?;
            let pages = inventory
                .structured_content
                .as_ref()
                .and_then(|v| v["pages"].as_array())
                .ok_or(ExternalError::InvalidReply)?;
            if session.tabs.iter().any(|tab| {
                !pages
                    .iter()
                    .any(|page| page["page_id"] == tab.page_id && page["addressable"] == true)
            }) {
                return Err(SessionError::TabIdentityChanged);
            }
            Some(inventory)
        };

        let mut args = args;
        if name == "browser_open"
            && args
                .get("page_id")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            // An explicit open within a named session may add a tab to that group's inventory.
            args["new_tab"] = json!(true);
        }
        let reply = if name == "browser_pages" {
            if let Some(inventory) = guarded_inventory {
                inventory
            } else {
                external.unified_call(name, args, settings).await?
            }
        } else {
            external.unified_call(name, args, settings).await?
        };
        if name == "browser_pages" {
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
            return Ok(CallToolResult::structured(inventory));
        }
        Ok(reply)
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
