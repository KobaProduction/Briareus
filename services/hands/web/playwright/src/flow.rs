//! Correlated MCP route/approval/upstream telemetry with a strict safe-field
//! boundary. No request bodies, URLs, selectors, credentials or page contents.
use briareus_hand_core::{PlaywrightFlowRecord, Telemetry};
use rmcp::model::CallToolRequestParams;
use std::future::Future;
use uuid::Uuid;

#[derive(Clone)]
pub struct Flow {
    telemetry: Telemetry,
    call_id: String,
    route: &'static str,
    session_id: String,
    page_target: &'static str,
    new_tab: &'static str,
    tool: String,
}

tokio::task_local! { static CURRENT: Flow; }

type Arguments = serde_json::Map<String, serde_json::Value>;

fn input_field<'a>(fields: Option<&'a Arguments>, name: &str) -> Option<&'a serde_json::Value> {
    fields.and_then(|arguments| arguments.get(name))
}

fn input_string<'a>(fields: Option<&'a Arguments>, name: &str) -> Option<&'a str> {
    input_field(fields, name).and_then(serde_json::Value::as_str)
}

fn safe_session_id(raw: Option<&str>) -> String {
    raw.filter(|id| {
        id.starts_with("bs_")
            && id.len() <= 64
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
    .unwrap_or("")
    .into()
}

fn flow_route(tool: &str, fields: Option<&Arguments>, raw_id: Option<&str>) -> &'static str {
    if matches!(tool, "browser_sessions" | "browser_session_create") {
        return "managed_catalog";
    }
    if raw_id.is_some() {
        return "managed";
    }
    let external = tool.starts_with("browser_external_")
        || input_string(fields, "mode") == Some("external")
        || input_string(fields, "page_id").is_some_and(|id| id.starts_with("ext_"));
    if external {
        "legacy_external"
    } else {
        "internal"
    }
}

fn flow_page_target(fields: Option<&Arguments>) -> &'static str {
    if input_string(fields, "page_id").is_some_and(|id| !id.is_empty()) {
        "provided"
    } else {
        "omitted"
    }
}

fn flow_new_tab(fields: Option<&Arguments>) -> &'static str {
    match input_field(fields, "new_tab") {
        Some(serde_json::Value::Bool(true)) => "explicit_true",
        Some(serde_json::Value::Bool(false)) => "explicit_false",
        Some(_) => "invalid",
        None => "unspecified",
    }
}

impl Flow {
    pub fn from_request(telemetry: Telemetry, request: &CallToolRequestParams, tool: &str) -> Self {
        let fields = request.arguments.as_ref();
        let raw_id = input_string(fields, "session_id");
        Self {
            telemetry,
            page_target: flow_page_target(fields),
            new_tab: flow_new_tab(fields),
            call_id: Uuid::new_v4().simple().to_string(),
            route: flow_route(tool, fields, raw_id),
            session_id: safe_session_id(raw_id),
            tool: tool.to_owned(),
        }
    }
}

pub async fn scope<T>(context: Flow, operation: impl Future<Output = T>) -> T {
    CURRENT.scope(context, operation).await
}

pub fn capture() -> Option<Flow> {
    CURRENT.try_with(Clone::clone).ok()
}

pub fn step(stage: &'static str, outcome: &'static str, detail: &str) {
    let _ = CURRENT.try_with(|flow| {
        flow.telemetry.record_playwright_flow(PlaywrightFlowRecord {
            call_id: &flow.call_id,
            route: flow.route,
            session_id: &flow.session_id,
            page_target: flow.page_target,
            new_tab: flow.new_tab,
            tool: &flow.tool,
            stage,
            outcome,
            detail,
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use briareus_hand_core::TelemetryConfig;
    use serde_json::json;
    use std::time::Duration;

    fn fixture_telemetry() -> Telemetry {
        Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-playwright".into(),
            scope: "playwright".into(),
            namespace: "test".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap()
    }

    fn trace(telemetry: &Telemetry, name: &str, args: serde_json::Value) -> Flow {
        let request = CallToolRequestParams::new(name.to_owned())
            .with_arguments(args.as_object().unwrap().clone());
        Flow::from_request(telemetry.clone(), &request, name)
    }

    #[test]
    fn trace_routes_are_derived_only_from_bounded_protocol_selectors() {
        let telemetry = fixture_telemetry();
        let internal = trace(
            &telemetry,
            "browser_pages",
            json!({"url":"https://sensitive.example/private"}),
        );
        assert_eq!(internal.route, "internal");
        assert_eq!(internal.session_id, "");
        let legacy = trace(&telemetry, "browser_connect", json!({"mode":"external"}));
        assert_eq!(legacy.route, "legacy_external");
        let managed = trace(
            &telemetry,
            "browser_open",
            json!({"session_id":"bs_example","url":"https://private.example/"}),
        );
        assert_eq!(managed.route, "managed");
        assert_eq!(managed.session_id, "bs_example");
    }

    #[test]
    fn telemetry_never_includes_private_urls_or_malformed_session_ids() {
        let telemetry = fixture_telemetry();
        let managed = trace(
            &telemetry,
            "browser_open",
            json!({"session_id":"bs_example","url":"https://private.example/"}),
        );
        assert!(
            !format!("{}{}{}", managed.call_id, managed.route, managed.session_id)
                .contains("private.example")
        );
        let malformed = trace(
            &telemetry,
            "browser_connect",
            json!({"session_id":"bs_\nsecret"}),
        );
        assert!(malformed.session_id.is_empty());
    }
}
