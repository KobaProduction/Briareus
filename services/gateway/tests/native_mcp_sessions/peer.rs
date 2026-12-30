use super::*;

pub(super) struct HandRoute<'a> {
    pub(super) path: &'static str,
    pub(super) name: &'static str,
    pub(super) state: &'a HandState,
}

pub(super) async fn hand_initialize_request(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
) -> reqwest::Response {
    gateway
        .request(
            route.path,
            Some(token),
            None,
            RpcInvocation::new(
                1,
                "initialize",
                json!({
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"rust-native-session-fixture","version":"1"}
                }),
            ),
        )
        .await
}

async fn assert_hand_initialized_notification(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let response = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(2, "notifications/initialized", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

fn session_from_hand_response(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(SESSION)
        .expect("session set by Hand")
        .to_str()
        .unwrap()
        .to_owned()
}

pub(super) async fn initialize_hand_session(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
) -> String {
    let response = hand_initialize_request(gateway, token, route).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{} initialize",
        route.name
    );
    let session = session_from_hand_response(&response);
    assert_eq!(
        response.json::<Value>().await.unwrap()["result"]["serverInfo"]["name"],
        route.name,
    );
    assert_hand_initialized_notification(gateway, token, route, &session).await;
    session
}

fn listed_tool_names(body: &Value) -> Vec<&str> {
    body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

async fn assert_hand_catalog_list(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let response = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(3, "tools/list", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(
        listed_tool_names(&body),
        ["identify_fixture", "add_numbers"]
    );
}

pub(super) async fn assert_hand_identify(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let identified = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(
                4,
                "tools/call",
                json!({"name":"identify_fixture","arguments":{}}),
            ),
        )
        .await;
    assert_eq!(identified.status(), StatusCode::OK);
    assert_eq!(
        identified.json::<Value>().await.unwrap()["result"]["structuredContent"]["provider"],
        route.name,
    );
}

async fn assert_hand_tool_catalog(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    assert_hand_catalog_list(gateway, token, route, session).await;
    assert_hand_identify(gateway, token, route, session).await;
}

fn has_catalog_entry(body: &Value, key: &str, expected: &str) -> bool {
    body["result"][key].as_array().unwrap().iter().any(|entry| {
        entry["uri"].as_str() == Some(expected) || entry["name"].as_str() == Some(expected)
    })
}

async fn assert_hand_resource_and_prompt_lists(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    for (number, method, key, expected) in [
        (5, "resources/list", "resources", "fixture://marker"),
        (6, "prompts/list", "prompts", "fixture_prompt"),
    ] {
        let response = gateway
            .request(
                route.path,
                Some(token),
                Some(session),
                RpcInvocation::new(number, method, json!({})),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.json::<Value>().await.unwrap();
        assert!(has_catalog_entry(&body, key, expected));
    }
}

async fn assert_hand_resource_read(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let response = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(7, "resources/read", json!({"uri":"fixture://marker"})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let result = response.json::<Value>().await.unwrap()["result"].to_string();
    assert!(result.contains(route.name));
}

async fn assert_hand_prompt_get(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let response = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(
                8,
                "prompts/get",
                json!({"name":"fixture_prompt","arguments":{}}),
            ),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let result = response.json::<Value>().await.unwrap()["result"].to_string();
    assert!(result.contains(route.name));
}

async fn assert_hand_resources_and_prompts(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    assert_hand_resource_and_prompt_lists(gateway, token, route, session).await;
    assert_hand_resource_read(gateway, token, route, session).await;
    assert_hand_prompt_get(gateway, token, route, session).await;
}

async fn assert_parallel_results(route: &HandRoute<'_>, responses: Vec<reqwest::Response>) {
    for (id, response) in responses.into_iter().enumerate() {
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "parallel request {id} on {}",
            route.name
        );
        let body = response.json::<Value>().await.unwrap();
        assert_eq!(body["result"]["structuredContent"]["result"], id + 3);
    }
    assert_eq!(route.state.tool_calls.load(Ordering::SeqCst), 12);
}

async fn assert_parallel_hand_calls(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let calls = (0..12).map(|id| {
        gateway.request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(
                100 + id,
                "tools/call",
                json!({"name":"add_numbers","arguments":{"left":id,"right":3}}),
            ),
        )
    });
    assert_parallel_results(route, join_all(calls).await).await;
}

async fn assert_rpc_error(response: reqwest::Response) {
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .json::<Value>()
            .await
            .unwrap()
            .get("error")
            .is_some()
    );
}

async fn assert_unknown_tool_rejected(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let invalid = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(
                250,
                "tools/call",
                json!({"name":"does_not_exist","arguments":{}}),
            ),
        )
        .await;
    assert_rpc_error(invalid).await;
}

pub(super) async fn assert_bearer_rejected(
    gateway: &Gateway,
    route: &HandRoute<'_>,
    session: &str,
    bearer: Option<&str>,
    id: i64,
) {
    let response = gateway
        .request(
            route.path,
            bearer,
            Some(session),
            RpcInvocation::new(id, "tools/list", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn assert_hand_rejections(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    assert_unknown_tool_rejected(gateway, token, route, session).await;
    assert_bearer_rejected(gateway, route, session, Some("invalid"), 251).await;
    assert_bearer_rejected(gateway, route, session, None, 252).await;
}

async fn exercise_authenticated_hand_route(gateway: &Gateway, token: &str, route: HandRoute<'_>) {
    let session = initialize_hand_session(gateway, token, &route).await;
    assert_hand_tool_catalog(gateway, token, &route, &session).await;
    assert_hand_resources_and_prompts(gateway, token, &route, &session).await;
    assert_parallel_hand_calls(gateway, token, &route, &session).await;
    assert_hand_rejections(gateway, token, &route, &session).await;
}

fn fixture_hand_routes<'a>(github: &'a Hand, signoz: &'a Hand) -> [HandRoute<'a>; 2] {
    [
        HandRoute {
            path: "/svc/github/mcp",
            name: "GitHub Synthetic",
            state: &github.state,
        },
        HandRoute {
            path: "/observability/signoz/mcp",
            name: "SigNoz Synthetic",
            state: &signoz.state,
        },
    ]
}

async fn assert_root_mcp_is_not_a_hand(gateway: &Gateway, token: &str) {
    let response = gateway
        .request(
            "/mcp",
            Some(token),
            None,
            RpcInvocation::new(900, "initialize", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn authenticated_frontend_sessions_relay_real_mcp_tools_resources_prompts_and_isolate_hands()
{
    let issuer = Issuer::start().await;
    let github = Hand::start("GitHub Synthetic").await;
    let signoz = Hand::start("SigNoz Synthetic").await;
    let gateway = Gateway::start(&issuer, &github, &signoz).await;
    let token = issuer.token();
    for route in fixture_hand_routes(&github, &signoz) {
        exercise_authenticated_hand_route(&gateway, &token, route).await;
    }
    assert_root_mcp_is_not_a_hand(&gateway, &token).await;
}
