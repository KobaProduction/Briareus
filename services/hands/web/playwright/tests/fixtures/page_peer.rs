use super::*;

impl MockPeer {
    fn frame_tree(&self, reply: &mut Value) {
        let url = self
            .state
            .targets
            .lock()
            .unwrap()
            .last()
            .map(|target| target["url"].clone())
            .unwrap_or(json!("about:blank"));
        reply["result"] = json!({
            "frameTree":{"frame":{"id":"root","loaderId":"loader-1","url":url}}
        });
    }

    async fn security_state(&self) {
        self.emit(
            json!({"method":"Security.visibleSecurityStateChanged","params":{
                "visibleSecurityState":{"securityState":"secure","certificateSecurityState":{
                    "protocol":"TLS 1.3","subjectName":"fixture.example","issuer":"Fixture CA",
                    "validFrom":1700000000,"validTo":1800000000,
                    "certificate":["raw-certificate-chain"]
                }}
            }}),
        )
        .await;
    }

    async fn screenshot(&self, request: &Value, reply: &mut Value) {
        let jpeg = request["params"]["format"] == "jpeg";
        if jpeg && self.state.screenshot_delay.load(Ordering::Relaxed) > 0 {
            self.emit(json!({"method":"Page.screencastFrame","params":{
                "sessionId":3,"data":"fixture-live-during-fallback","metadata":{
                    "deviceWidth":1280,"deviceHeight":720
                }
            }}))
            .await;
        }
        reply["result"] = if jpeg {
            json!({"data":"fixture-fallback-jpeg"})
        } else {
            json!({"data":"iVBORw0KGgo="})
        };
    }

    fn layout_metrics(&self, reply: &mut Value) {
        let (w, h) = self.state.viewport.lock().unwrap().unwrap_or((1024, 768));
        reply["result"] = json!({
            "cssContentSize":{"x":0,"y":0,"width":100,"height":200},
            "cssVisualViewport":{"clientWidth":w,"clientHeight":h}
        });
    }

    pub(super) async fn page(&self, method: &str, request: &Value, reply: &mut Value) {
        match method {
            "Page.navigate" => self.navigate(request, reply).await,
            "Page.getFrameTree" => self.frame_tree(reply),
            "Security.enable" => self.security_state().await,
            "Page.captureScreenshot" => self.screenshot(request, reply).await,
            "Page.getLayoutMetrics" => self.layout_metrics(reply),
            "Page.startScreencast" => self.screencast(request, reply).await,
            _ => {}
        }
    }

    async fn send_delayed_frame(&self) {
        if tokio::time::timeout(
            Duration::from_secs(5),
            self.state.frame_on_navigation.notified(),
        )
        .await
        .is_err()
        {
            return;
        }
        self.emit(json!({"method":"Page.screencastFrame","params":{
            "sessionId":2,"data":"fixture-during-navigation",
            "metadata":{"deviceWidth":1024,"deviceHeight":768}
        }}))
        .await;
    }

    async fn emit_screencast_frame(&self, request: &Value) {
        self.emit(json!({"method":"Page.screencastFrame",
            "sessionId":request["sessionId"],"params":{
                "sessionId":1,"data":"fixture-jpeg","metadata":{
                    "deviceWidth":1280,"deviceHeight":720
                }
            }
        }))
        .await;
    }

    async fn screencast(&self, request: &Value, reply: &mut Value) {
        if self
            .state
            .reject_screencast_once
            .swap(false, Ordering::Relaxed)
        {
            *reply = json!({"id":request["id"],"error":{
                "code":-32000,"message":"fixture renderer unavailable"
            }});
            return;
        }
        if self.state.suppress_frames.load(Ordering::Relaxed) {
            let owner = self.clone();
            tokio::spawn(async move { owner.send_delayed_frame().await });
        } else {
            self.emit_screencast_frame(request).await;
        }
    }

    fn set_viewport(&self, request: &Value) {
        *self.state.viewport.lock().unwrap() = Some((
            request["params"]["width"].as_u64().unwrap(),
            request["params"]["height"].as_u64().unwrap(),
        ));
    }

    async fn download_events(&self) {
        let path = self.state.transfer.lock().unwrap().clone().unwrap();
        std::fs::write(path.join("fixture-guid"), b"fixture-download").unwrap();
        for event in [
            json!({"method":"Browser.downloadWillBegin","params":{
                "frameId":"root","guid":"fixture-guid","suggestedFilename":"fixture.txt"
            }}),
            json!({"method":"Browser.downloadProgress","params":{
                "guid":"fixture-guid","state":"completed"
            }}),
        ] {
            self.emit(event).await;
        }
    }

    pub(super) async fn input(&self, method: &str, request: &Value, reply: &mut Value) {
        match method {
            "Storage.getCookies" => {
                reply["result"] = json!({"cookies":[
                    {"domain":"fixture.example","path":"/private","name":"sid","value":"cookie-private"},
                    {"domain":"elsewhere.example","path":"/","name":"keep","value":"unrelated"}
                ]})
            }
            "Browser.setDownloadBehavior" => {
                if let Some(path) = request["params"]["downloadPath"].as_str() {
                    *self.state.transfer.lock().unwrap() = Some(path.into());
                }
            }
            "Emulation.setDeviceMetricsOverride" => self.set_viewport(request),
            "DOM.getDocument" => reply["result"] = json!({"root":{"nodeId":1}}),
            "DOM.querySelectorAll" => reply["result"] = json!({"nodeIds":[2]}),
            "Input.dispatchMouseEvent" => self.mouse(request, reply).await,
            _ => {}
        }
    }

    async fn mouse(&self, request: &Value, reply: &mut Value) {
        let kind = &request["params"]["type"];
        if *kind == "mousePressed"
            && self
                .state
                .reject_mouse_press_once
                .swap(false, Ordering::Relaxed)
        {
            *reply = json!({"id":request["id"],"error":{
                "code":-32000,"message":"fixture rejected mouse press"
            }});
        } else if *kind == "mouseReleased"
            && self.state.download_next.swap(false, Ordering::Relaxed)
        {
            self.download_events().await;
        }
    }

    fn evaluate_element(&self, script: &str) -> Value {
        let params: Value = serde_json::from_str(
            script
                .rsplit_once(")(")
                .unwrap()
                .1
                .strip_suffix(')')
                .unwrap(),
        )
        .unwrap();
        match params["ref"].as_str() {
            Some("e2") => json!({"state":"overlay"}),
            Some("e3") => json!({"state":"stale"}),
            _ if params["action"] == "select" => {
                json!({"state":"ready","selected":[params["value"]]})
            }
            _ => json!({"state":"ready","x":40,"y":50}),
        }
    }

    fn viewport_dimensions(&self) -> Value {
        let (width, height) = self.state.viewport.lock().unwrap().unwrap_or((1280, 720));
        json!({"width":width,"height":height})
    }

    fn evaluated_value(&self, script: &str) -> Value {
        if script.contains("chrome.developerPrivate") {
            return json!({"inDeveloperMode":false,"extensions":[],"eligibleExtensionIds":[]});
        }
        if script.contains("document.readyState") {
            return json!(true);
        }
        if script.contains("const elements = [...document.querySelectorAll") {
            return self.evaluate_element(script);
        }
        if script.contains("window.innerWidth") {
            return self.viewport_dimensions();
        }
        json!({"text":"fixture body","text_truncated":false,"elements":[],"element_count":0})
    }

    pub(super) fn evaluate(&self, request: &Value, reply: &mut Value) -> bool {
        let script = request["params"]["expression"].as_str().unwrap_or("");
        if script.contains("const body = document.body")
            && self
                .state
                .fail_snapshot_evaluation_once
                .swap(false, Ordering::Relaxed)
        {
            reply["result"] = json!({
                "exceptionDetails":{"text":"synthetic-private-page-content"}
            });
            return true;
        }
        reply["result"] = json!({"result":{
            "type":"object","value":self.evaluated_value(script)
        }});
        false
    }

    async fn emit_fixture_event(&self, method: &str, request: &Value) {
        let event = match method {
            "Test.detach" => json!({
                "method":"Target.detachedFromTarget",
                "params":{"sessionId":request["sessionId"]}
            }),
            "Test.event" => json!({
                "method":"Page.loadEventFired","sessionId":"fixture-session",
                "params":{"timestamp":1}
            }),
            _ => return,
        };
        self.emit(event).await;
    }

    pub(super) async fn test_actions(&self, method: &str, request: &Value, reply: &mut Value) {
        match method {
            "Test.reject" => {
                *reply = json!({"id":request["id"],"error":{
                    "code":-32000,"message":"never expose this provider payload"
                }})
            }
            "Test.crossSession" => reply["sessionId"] = json!("wrong-session"),
            _ => self.emit_fixture_event(method, request).await,
        }
    }

    pub(super) fn delay(&self, method: &str, request: &Value) -> u64 {
        match method {
            "Browser.getVersion" => self.state.delay_version.load(Ordering::Relaxed) as u64,
            "Target.attachToTarget"
                if matches!(
                    request["params"]["targetId"].as_str(),
                    Some("late-target" | "cancel-target")
                ) =>
            {
                self.state.delay_attach.load(Ordering::Relaxed) as u64
            }
            "Target.detachFromTarget" => self.state.delay_detach.load(Ordering::Relaxed) as u64,
            "Test.slow" => 150,
            "Test.late" => 200,
            "Page.captureScreenshot" if request["params"]["format"] == "jpeg" => {
                self.state.screenshot_delay.load(Ordering::Relaxed) as u64
            }
            _ => 0,
        }
    }
}
