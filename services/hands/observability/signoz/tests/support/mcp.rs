//! Reusable real-transport fixture for SigNoz native MCP integration contracts.
use reqwest::{Client, RequestBuilder, Response};
use serde_json::{Value, json};

pub fn parse(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .find_map(|data| serde_json::from_str::<Value>(data).ok())
            .expect("MCP JSON/SSE frame")
    })
}

pub fn post(client: &Client, url: &str, session: Option<&str>) -> RequestBuilder {
    let request = client
        .post(url)
        .header("Accept", "application/json, text/event-stream");
    match session {
        Some(session) => request.header("Mcp-Session-Id", session),
        None => request,
    }
}

pub fn session_id(response: &Response) -> Option<String> {
    response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

pub async fn initialize(client: &Client, url: &str, client_name: &str) -> Option<String> {
    let body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-03-26","capabilities":{},
        "clientInfo":{"name":client_name,"version":"1"}
    }});
    let response = post(client, url, None).json(&body).send().await.unwrap();
    assert!(
        response.status().is_success(),
        "MCP initialize: {}",
        response.status()
    );
    let session = session_id(&response);
    let result = parse(&response.text().await.unwrap());
    assert_eq!(result["result"]["serverInfo"]["name"], "signoz");
    session
}
