use super::*;
// Synthetic Gateway audit is provided only by the loopback local-ui-dev binary.
// The full App.vue consumes it through the real Panel API and realtime bridge.
static DEMO_AUDIT_EPOCH: OnceLock<i64> = OnceLock::new();
fn demo_outcome(index: u64, processing: bool) -> Value {
    if processing {
        Value::Null
    } else if index == 125 {
        json!("interrupted")
    } else if index.is_multiple_of(7) {
        json!("tool_error")
    } else {
        json!("succeeded")
    }
}
fn demo_call(audit: &DemoAudit, index: u64, epoch: i64) -> Value {
    let failed = index.is_multiple_of(7);
    let processing = index == 131 && !audit.complete_latest.load(Ordering::Acquire);
    let interrupted = index == 125;
    let outcome = demo_outcome(index, processing);
    json!({
        "id": 1000 + index * 10,
        "service": if index.is_multiple_of(3) { "playwright" } else { "server" },
        "tool": if index.is_multiple_of(3) { "browser_open" } else { "terminal_exec" },
        "occurred_at_ms": epoch - ((131-index) as i64 * 24_000),
        "phase": if processing { "processing" } else if interrupted { "interrupted" } else { "finished" },
        "http_status": if processing || interrupted { Value::Null } else if failed { json!(500) } else { json!(200) },
        "mcp_outcome": outcome,
        "duration_ms": if processing || interrupted { Value::Null } else { json!(10 + index) },
    })
}
pub(super) fn demo_calls(audit: &DemoAudit) -> Vec<Value> {
    let epoch = *DEMO_AUDIT_EPOCH.get_or_init(|| chrono::Utc::now().timestamp_millis());
    (0..132_u64)
        .rev()
        .map(|index| demo_call(audit, index, epoch))
        .collect()
}

#[derive(Deserialize)]
pub(super) struct DemoRecentQuery {
    before: Option<u64>,
    limit: Option<usize>,
}
pub(super) async fn private_audit(
    State(s): State<PrivateState>,
    headers: HeaderMap,
    Query(query): Query<DemoRecentQuery>,
) -> Response {
    if !s.credentials.service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let limit = query.limit.unwrap_or(100);
    if !(1..=100).contains(&limit) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if s.audit.unavailable.load(Ordering::Acquire) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(demo_recent(&s.audit, query, limit)).into_response()
}
pub(super) async fn private_search(
    State(s): State<PrivateState>,
    headers: HeaderMap,
    Query(params): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    if !s.credentials.service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if s.audit.unavailable.load(Ordering::Acquire) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let (limit, offset, anchor) = page_bounds(&params);
    let mut matching = demo_matching(&s.audit, Some(anchor));
    matching.retain(|row| matches_call(row, &params) && in_range(row, &params));
    sort_calls(&mut matching, &params);
    page_response(matching, limit, offset, anchor)
}

type Filters = std::collections::BTreeMap<String, String>;
fn page_bounds(params: &Filters) -> (usize, usize, u64) {
    let number = |name: &str| params.get(name).and_then(|v| v.parse::<u64>().ok());
    let limit = number("size").unwrap_or(25).clamp(1, 100) as usize;
    let offset = (number("page").unwrap_or(1) as usize)
        .saturating_sub(1)
        .saturating_mul(limit);
    let anchor = number("before").unwrap_or(4096);
    (limit, offset, anchor)
}

fn matches_call(row: &Value, params: &Filters) -> bool {
    let status = match row["mcp_outcome"].as_str() {
        Some("succeeded") => "succeeded",
        Some("tool_error") => "failed",
        Some("interrupted") => "interrupted",
        _ => "processing",
    };
    params.get("status").is_none_or(|v| v == status)
        && ["service", "tool"]
            .into_iter()
            .all(|k| params.get(k).is_none_or(|v| row[k] == *v))
        && params
            .get("actor")
            .is_none_or(|v| demo_actor(row["id"].as_u64().unwrap_or_default())["label"] == *v)
}

fn in_range(row: &Value, params: &Filters) -> bool {
    let number = |name: &str| params.get(name).and_then(|v| v.parse::<u64>().ok());
    let duration = row["duration_ms"].as_f64();
    let time = row["occurred_at_ms"].as_u64().unwrap_or_default();
    number("from").is_none_or(|n| time >= n)
        && number("to").is_none_or(|n| time <= n)
        && params
            .get("min")
            .and_then(|s| s.parse::<f64>().ok())
            .is_none_or(|n| duration.is_some_and(|d| d >= n))
        && params
            .get("max")
            .and_then(|s| s.parse::<f64>().ok())
            .is_none_or(|n| duration.is_some_and(|d| d <= n))
}

fn sort_calls(matching: &mut [Value], params: &Filters) {
    match params.get("sort").map(String::as_str) {
        Some("oldest") => matching.reverse(),
        Some("fastest") => matching.sort_by_key(|r| r["duration_ms"].as_u64().unwrap_or(u64::MAX)),
        Some("slowest") => matching
            .sort_by_key(|r| std::cmp::Reverse(r["duration_ms"].as_u64().unwrap_or_default())),
        _ => {}
    }
}

fn page_response(matching: Vec<Value>, limit: usize, offset: usize, anchor: u64) -> Response {
    let count = matching.len();
    let records = matching
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect::<Vec<_>>();
    Json(
        json!({"version":1,"records":records,"total_calls":count,"limit":limit,"anchor":anchor,
    "scan_limited":false,"has_more":offset.saturating_add(limit)<count,"next_before":null,
    "journal_bytes":4096,"journal_limit_bytes":268435456}),
    )
    .into_response()
}

fn demo_matching(audit: &DemoAudit, before: Option<u64>) -> Vec<Value> {
    demo_calls(audit)
        .into_iter()
        .filter(|row| before.is_none_or(|cursor| row["id"].as_u64().is_some_and(|id| id < cursor)))
        .collect()
}
fn demo_recent(audit: &DemoAudit, query: DemoRecentQuery, limit: usize) -> Value {
    let matching = demo_matching(audit, query.before);
    let has_more = matching.len() > limit;
    let records: Vec<_> = matching.into_iter().take(limit).collect();
    let next_before = if has_more {
        records.last().and_then(|row| row["id"].as_u64())
    } else {
        None
    };
    json!({
        "version":1,"records":records,"total_calls":132,"limit":limit,
        "scan_limited":false,"has_more":has_more,"next_before":next_before,
        "journal_bytes":4096,"journal_limit_bytes":268435456
    })
}
#[cfg(test)]
mod audit_fixture_tests {
    use super::*;

    fn private_test_app() -> (Router, Arc<Credentials>) {
        let credentials = Arc::new(Credentials::new());
        let state = PrivateState {
            credentials: credentials.clone(),
            public_origin: "http://127.0.0.1:18080".into(),
            audit: Arc::new(DemoAudit::default()),
        };
        let app = Router::new()
            .route("/internal/audit/v1/recent", get(private_audit))
            .route("/internal/audit/v1/search", get(private_search))
            .route("/internal/audit/v1/detail", post(private_audit_detail))
            .route("/internal/audit/v1/actors", post(private_audit_actors))
            .with_state(state);
        (app, credentials)
    }

    fn audit_request(
        credentials: &Credentials,
        node: &str,
    ) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .method("POST")
            .uri(format!("/internal/audit/v1/detail?id=2310&node={node}"))
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", credentials.service),
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                json!({"token":credentials.caller}).to_string(),
            ))
            .unwrap()
    }

    fn recent_request(credentials: Option<&Credentials>) -> axum::http::Request<axum::body::Body> {
        let mut builder = axum::http::Request::builder().uri("/internal/audit/v1/recent?limit=100");
        if let Some(credentials) = credentials {
            builder = builder.header(
                header::AUTHORIZATION,
                format!("Bearer {}", credentials.service),
            );
        }
        builder.body(axum::body::Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn private_audit_recent_requires_service_auth() {
        let (app, credentials) = private_test_app();
        let unauthorized = app.clone().oneshot(recent_request(None)).await.unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let authorized = app
            .oneshot(recent_request(Some(&credentials)))
            .await
            .unwrap();
        assert_eq!(authorized.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn private_audit_recent_paginates_without_actor_data() {
        let (app, credentials) = private_test_app();
        let page = app
            .oneshot(recent_request(Some(&credentials)))
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(page.into_body(), 65536).await.unwrap();
        let recent: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(recent["records"].as_array().unwrap().len(), 100);
        assert_eq!(recent["total_calls"], 132);
        assert!(recent["records"][0].get("actor").is_none());
    }

    async fn response_json(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn private_audit_detail_enforces_node_and_filters_request() {
        let (app, credentials) = private_test_app();
        let wrong = app
            .clone()
            .oneshot(audit_request(&credentials, "wrong-node"))
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
        let detail = app
            .oneshot(audit_request(&credentials, DEMO_NODE))
            .await
            .unwrap();
        assert_eq!(detail.status(), StatusCode::OK);
        let value = response_json(detail).await;
        assert_eq!(value["actor"]["login"], "local-operator");
        assert_eq!(value["request"]["filtered"], true);
        assert_eq!(value["summary"]["id"], 2310);
    }

    #[test]
    fn synthetic_history_is_bounded_sorted_and_contains_only_diagnostic_fields() {
        let audit = DemoAudit::default();
        let calls = demo_calls(&audit);
        assert_eq!(calls.len(), 132);
        assert!(
            calls
                .windows(2)
                .all(|pair| pair[0]["id"].as_u64() > pair[1]["id"].as_u64())
        );
        assert_eq!(calls[0]["phase"], "processing");
        assert!(calls.iter().all(|call| call.get("arguments").is_none()
            && call.get("subject").is_none()
            && call.get("actor").is_none()));
    }
}

fn demo_actor(id: u64) -> Value {
    json!({"kind":"oidc_account","label":if id.is_multiple_of(20) {
        "account-0123456789abcdef0123456789abcdef"
    } else {
        "account-fedcba9876543210fedcba9876543210"
    },"login":if id.is_multiple_of(20) {"local-admin"} else {"local-operator"}})
}
#[derive(Deserialize)]
pub(super) struct DemoDetailQuery {
    id: u64,
    node: String,
}
pub(super) async fn private_audit_detail(
    State(s): State<PrivateState>,
    headers: HeaderMap,
    Query(query): Query<DemoDetailQuery>,
    Json(body): Json<VerifyBody>,
) -> Response {
    if !s.credentials.service_authorized(&headers) || body.token != s.credentials.caller {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if query.node != DEMO_NODE {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(summary) = demo_calls(&s.audit)
        .into_iter()
        .find(|row| row["id"] == query.id)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(demo_detail(query.id, summary)).into_response()
}
fn demo_detail(id: u64, mut summary: Value) -> Value {
    let completed = summary["phase"] != "processing";
    summary["session_label"] = json!(format!("session-{:032x}", id % 60));
    if completed {
        summary["trace_id"] = json!(format!("{id:032x}"));
        summary["span_id"] = json!(format!("{id:016x}"));
    }
    json!({
        "version":1,"node":DEMO_NODE,"id":id,
        "actor":demo_actor(id),"summary":summary,"signature":null,
        "request":{"state":"recorded","filtered":true,"value":{
            "jsonrpc":"2.0","method":"tools/call",
            "params":{"name":summary["tool"],"arguments":{"limit":5}}
        }},
        "response":if completed { json!({"state":"recorded","filtered":true,"value":{"isError":summary["mcp_outcome"]=="tool_error"}}) }
            else { json!({"state":"not_recorded"}) }
    })
}
#[derive(Deserialize)]
pub(super) struct DemoActorsBody {
    token: String,
    ids: Vec<u64>,
}
#[derive(Deserialize)]
pub(super) struct DemoNodeQuery {
    node: String,
}
pub(super) async fn private_audit_actors(
    State(s): State<PrivateState>,
    headers: HeaderMap,
    Query(query): Query<DemoNodeQuery>,
    Json(body): Json<DemoActorsBody>,
) -> Response {
    if !s.credentials.service_authorized(&headers) || body.token != s.credentials.caller {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if query.node != DEMO_NODE || body.ids.is_empty() || body.ids.len() > 100 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let known: BTreeSet<_> = demo_calls(&s.audit)
        .into_iter()
        .filter_map(|row| row["id"].as_u64())
        .collect();
    if body.ids.iter().any(|id| !known.contains(id)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({"version":1,"node":DEMO_NODE,"records":body.ids.into_iter().map(|id| json!({"id":id,"actor":demo_actor(id)})).collect::<Vec<_>>()})).into_response()
}
