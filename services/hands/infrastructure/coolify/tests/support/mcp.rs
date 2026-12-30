use super::*;

pub(super) fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

pub struct Mcp {
    client: reqwest::Client,
    url: String,
    session: Option<String>,
    next_id: u64,
    pub info: Value,
}
impl Mcp {
    pub async fn connect(fixture: &Fixture) -> Self {
        let mut client = Self {
            client: http(),
            url: format!("{}/mcp", fixture.url),
            session: None,
            next_id: 1,
            info: Value::Null,
        };
        client.info=client.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{"extensions":{"io.modelcontextprotocol/skills":{}}},"clientInfo":{"name":"native-contract-test","version":"1"}})).await;
        let response = client
            .request(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        client
    }
    fn request(&self, body: Value) -> reqwest::RequestBuilder {
        let mut request = self
            .client
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25")
            .json(&body);
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session);
        }
        request
    }
    fn response_message(body: &str, id: u64) -> Value {
        serde_json::from_str(body).unwrap_or_else(|_| {
            body.lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .filter_map(|data| serde_json::from_str::<Value>(data).ok())
                .find(|response| response["id"] == id)
                .expect("MCP response")
        })
    }

    async fn send_rpc(&self, method: &str, params: Value, id: u64) -> reqwest::Response {
        let response = self
            .request(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{method}: {}",
            response.status()
        );
        response
    }

    pub async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let response = self.send_rpc(method, params, id).await;
        if let Some(session) = response.headers().get("Mcp-Session-Id") {
            self.session = Some(session.to_str().unwrap().into());
        }
        let message = Self::response_message(&response.text().await.unwrap(), id);
        assert_eq!(message["id"], id);
        assert!(message.get("error").is_none(), "{method}: RPC error");
        message["result"].clone()
    }
    pub async fn call(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name":name,"arguments":args}))
            .await
    }
    pub async fn success(&mut self, name: &str, args: Value) -> Value {
        let result = self.call(name, args).await;
        assert_ne!(result["isError"], true, "{name}: tool failed");
        result
    }
    pub async fn denied(&mut self, name: &str, args: Value) -> String {
        let result = self.call(name, args).await;
        assert_eq!(result["isError"], true, "{name}: expected rejection");
        result["content"][0]["text"].as_str().unwrap().to_owned()
    }
}
