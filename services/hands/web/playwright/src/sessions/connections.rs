use super::*;

impl Sessions {
    pub(super) async fn connection(&self, id: &str) -> Result<External, SessionError> {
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

    pub(super) async fn operation_lock(&self, id: &str) -> Arc<Mutex<()>> {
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
        self.activity.touch(id);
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
        let connected = self.finish_connect(id, &external).await?;
        if !Self::transport_active(&status) {
            self.activity.opened(id);
        }
        Ok(connected)
    }

    pub async fn disconnect(&self, id: &str) -> Result<Value, SessionError> {
        let operation_lock = self.operation_lock(id).await;
        let _guard = operation_lock.lock().await;
        let external = self.connection(id).await?;
        let mut result = external.disconnect().await?;
        self.lease_activity.lock().await.remove(id);
        self.activity.forget(id);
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
        self.activity.forget(id);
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
}
