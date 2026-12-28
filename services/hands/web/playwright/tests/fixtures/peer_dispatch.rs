use super::*;

impl MockPeer {
    pub(super) fn page_method(method: &str) -> bool {
        matches!(
            method,
            "Page.navigate"
                | "Page.getFrameTree"
                | "Security.enable"
                | "Page.captureScreenshot"
                | "Page.getLayoutMetrics"
                | "Page.startScreencast"
        )
    }

    pub(super) async fn route(&self, method: &str, request: &Value, reply: &mut Value) -> bool {
        match fake_route(method) {
            FakeRoute::Target => self.target(method, request, reply),
            FakeRoute::Page => self.page(method, request, reply).await,
            FakeRoute::Runtime => return self.evaluate(request, reply),
            FakeRoute::Test => self.test_actions(method, request, reply).await,
            FakeRoute::Input => self.input(method, request, reply).await,
        }
        false
    }

    fn schedule_reply(&self, reply: Value, delay: u64) {
        let owner = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            owner.emit(reply).await;
        });
    }

    pub(super) async fn handle(&self, request: Value) -> bool {
        self.state.requests.lock().unwrap().push(request.clone());
        self.state.first_request.notify_one();
        let method = request["method"].as_str().unwrap();
        if method == "Test.close"
            || (method == "Network.deleteCookies"
                && self.state.drop_delete_reply.swap(false, Ordering::SeqCst))
        {
            let _ = self.tx.send(Message::Close(None)).await;
            return false;
        }
        let mut reply = self.initial_reply(&request);
        if self.route(method, &request, &mut reply).await {
            self.emit(reply).await;
        } else {
            self.schedule_reply(reply, self.delay(method, &request));
        }
        true
    }
}
