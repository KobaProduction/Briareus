use super::*;

impl MockPeer {
    pub(super) async fn emit(&self, value: Value) {
        let _ = self.tx.send(Message::Text(value.to_string().into())).await;
    }

    pub(super) fn initial_reply(&self, request: &Value) -> Value {
        let method = request["method"].as_str().unwrap();
        let mut reply = json!({"id":request["id"],"result":{"method":method}});
        if let Some(session) = request.get("sessionId") {
            reply["sessionId"] = session.clone();
        }
        if method == "Target.attachToTarget" {
            reply["result"] = json!({"sessionId":self.attachment_session(request)});
        }
        reply
    }

    fn attachment_session(&self, request: &Value) -> String {
        let target = request["params"]["targetId"].as_str().unwrap_or("");
        if matches!(target, "late-target" | "detach-target" | "cancel-target") {
            let index = self
                .state
                .special_attach_sequence
                .fetch_add(1, Ordering::Relaxed);
            format!("{target}-session-{index}")
        } else {
            "fixture-session".into()
        }
    }

    fn target_inventory(&self, request: &Value, reply: &mut Value) {
        if self
            .state
            .reject_inventory_once
            .swap(false, Ordering::Relaxed)
        {
            *reply = json!({"id":request["id"],"error":{
                "code":-32000,"message":"fixture inventory unavailable"
            }});
        } else {
            reply["result"] = json!({"targetInfos":*self.state.targets.lock().unwrap()});
        }
    }

    fn target_create(&self, request: &Value, reply: &mut Value) {
        if request["params"]["url"] == "about:blank#briareus-v1-idle"
            && self.state.reject_idle_target.load(Ordering::Relaxed)
        {
            *reply = json!({"id":request["id"],"error":{
                "code":-32000,"message":"fixture: idle page creation failed"
            }});
            return;
        }
        let id = format!(
            "page-{}",
            self.state.next_target.fetch_add(1, Ordering::Relaxed) + 1
        );
        self.state.targets.lock().unwrap().push(json!({
            "targetId":id,"type":"page","title":"","url":request["params"]["url"]
        }));
        reply["result"] = json!({"targetId":id});
    }

    fn remove_target(&self, target: &Value) {
        self.state
            .targets
            .lock()
            .unwrap()
            .retain(|t| t["targetId"] != *target);
    }

    fn schedule_target_removal(&self, id: Value, delay: usize) {
        if delay == 0 {
            self.remove_target(&id);
        } else {
            let owner = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                owner.remove_target(&id);
            });
        }
    }

    fn count_last_target_close(&self, id: &Value) {
        let targets = self.state.targets.lock().unwrap();
        if targets.len() == 1 && targets[0]["targetId"] == *id {
            self.state
                .last_physical_closes
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn target_close(&self, request: &Value, reply: &mut Value) {
        let id = request["params"]["targetId"].clone();
        self.count_last_target_close(&id);
        let delay = self.state.close_delay.load(Ordering::Relaxed);
        self.schedule_target_removal(id, delay);
        reply["result"] = json!({"success":true});
    }

    pub(super) fn target(&self, method: &str, request: &Value, reply: &mut Value) {
        match method {
            "Target.getBrowserContexts" => reply["result"] = json!({"browserContextIds":[]}),
            "Target.getTargets" => self.target_inventory(request, reply),
            "Target.createTarget" => self.target_create(request, reply),
            "Target.closeTarget" => self.target_close(request, reply),
            _ => {}
        }
    }

    async fn navigation_event(&self, event: Value) {
        let delay = self.state.navigation_delay.load(Ordering::Relaxed);
        if delay > 0
            && event["method"] == "Page.lifecycleEvent"
            && event["params"]["loaderId"] == "loader-1"
        {
            let owner = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                owner.emit(event).await;
            });
        } else {
            self.emit(event).await;
        }
    }

    pub(super) async fn navigate(&self, request: &Value, reply: &mut Value) {
        if self.state.navigation_delay.load(Ordering::Relaxed) > 0 {
            self.state.frame_on_navigation.notify_waiters();
        }
        {
            let mut targets = self.state.targets.lock().unwrap();
            targets.last_mut().unwrap()["url"] = request["params"]["url"].clone();
            targets.last_mut().unwrap()["title"] = json!("Fixture document");
        }
        reply["result"] = json!({"frameId":"root","loaderId":"loader-1"});
        self.navigation_events(request).await;
    }

    async fn navigation_events(&self, request: &Value) {
        for event in [
            json!({"method":"Page.lifecycleEvent","sessionId":request["sessionId"],"params":{"frameId":"root","loaderId":"old","name":"DOMContentLoaded"}}),
            json!({"method":"Network.responseReceived","sessionId":request["sessionId"],"params":{"frameId":"root","loaderId":"loader-1","type":"Document","response":{"status":201}}}),
            json!({"method":"Page.lifecycleEvent","sessionId":request["sessionId"],"params":{"frameId":"root","loaderId":"loader-1","name":"DOMContentLoaded"}}),
        ] {
            self.navigation_event(event).await;
        }
    }
}
