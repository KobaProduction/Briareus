use super::*;

async fn assert_mcp_passive_status(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
) {
    use rmcp::model::CallToolRequestParams;
    assert_eq!(client.peer().list_all_tools().await.unwrap().len(), 30);
    let status = client
        .peer()
        .call_tool(CallToolRequestParams::new("browser_status"))
        .await
        .unwrap();
    assert_eq!(status.structured_content.unwrap()["context_usable"], false);
}

fn assert_native_operator_frame_ack(fixture: &Fixture) {
    assert!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request["method"] == "Page.screencastFrameAck")
    );
}

async fn finish_native_operator(
    fixture: &Fixture,
    browser: &Browser,
    server: tokio::task::JoinHandle<()>,
) {
    browser.shutdown().await;
    server.abort();
    assert_native_operator_frame_ack(fixture);
}

async fn assert_mcp_owner_catalog(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
) -> String {
    use rmcp::model::CallToolRequestParams;
    assert_mcp_passive_status(client).await;
    let opened = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("browser_open").with_arguments(
                json!({"url":"https://fixture.example/page"})
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(opened.is_error, Some(true));
    let body = opened.structured_content.unwrap();
    assert_eq!(body["http_status"], 201);
    body["page_id"].as_str().unwrap().into()
}

async fn assert_operator_rejects_unauthenticated(endpoint: &str) {
    use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};
    let (mut socket, _) = connect_async(endpoint).await.unwrap();
    let message = socket.next().await.unwrap().unwrap();
    assert!(matches!(message, WsMessage::Close(Some(frame)) if u16::from(frame.code) == 4401));
}

async fn require_live_operator_jpeg(socket: &mut OperatorWs) {
    // A fallback frame may precede the live stream; neither grants access.
    let frame = operator_until(socket, WAIT, |value| {
        value["type"] == "frame" && value["data"] == "fixture-jpeg"
    })
    .await;
    assert_eq!(frame["data"], "fixture-jpeg");
}

async fn assert_operator_frame_and_revoke(socket: &mut OperatorWs, id: &str) {
    let state = operator_kind(socket, "state", WAIT).await;
    assert_eq!(state["selected_page_id"], id);
    require_live_operator_jpeg(socket).await;
    operator_send(
        socket,
        json!({
            "type":"set_page_agent_access","page_id":id,"allowed":false
        }),
    )
    .await;
    let revoked = operator_kind(socket, "state", WAIT).await;
    assert_eq!(revoked["pages"][0]["page_agent_access"], false);
}

async fn assert_revoked_mcp_snapshot(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    id: &str,
) {
    use rmcp::model::CallToolRequestParams;
    let denied = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("browser_snapshot")
                .with_arguments(json!({"page_id":id}).as_object().cloned().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(denied.is_error, Some(true));
}

pub(super) async fn release_operator_socket(socket: &mut OperatorWs, browser: &Browser) {
    operator_send(socket, json!({"type":"release"})).await;
    tokio::time::timeout(WAIT, async {
        while browser.tabs().operator_count().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn assert_native_operator_protocol(
    address: std::net::SocketAddr,
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    browser: &Browser,
) {
    let id = assert_mcp_owner_catalog(client).await;
    let endpoint = format!("ws://{address}/operator/ws");
    assert_operator_rejects_unauthenticated(&endpoint).await;
    let mut socket = operator_socket(&endpoint).await;
    assert_operator_frame_and_revoke(&mut socket, &id).await;
    assert_revoked_mcp_snapshot(client, &id).await;
    release_operator_socket(&mut socket, browser).await;
}

#[tokio::test]
async fn native_http_mcp_and_operator_contract() {
    use rmcp::{ServiceExt, transport::StreamableHttpClientTransport};
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let (address, server) = native_mcp_app(&browser).await;
    let client = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "http://{address}/mcp"
        )))
        .await
        .unwrap();
    assert_native_operator_protocol(address, &client, &browser).await;
    drop(client);
    finish_native_operator(&fixture, &browser, server).await;
}
