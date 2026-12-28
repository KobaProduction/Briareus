use super::*;

impl Sessions {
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
        self.activity.touch(id);
        self.release_pending.lock().await.remove(id);
        let result = request.dispatch().await;
        // Preserve the lease even if the upstream result became uncertain.
        self.lease_activity
            .lock()
            .await
            .insert(id.to_owned(), Instant::now());
        self.activity.touch(id);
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

    pub(super) async fn guarded_inventory(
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
