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

impl Flow {
    pub fn from_request(telemetry: Telemetry, request: &CallToolRequestParams, tool: &str) -> Self {
        let fields = request.arguments.as_ref();
        let raw_id = fields
            .and_then(|m| m.get("session_id"))
            .and_then(serde_json::Value::as_str);
        let session_id = raw_id
            .filter(|s| {
                s.starts_with("bs_")
                    && s.len() <= 64
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
            .unwrap_or("")
            .to_owned();
        let route = if tool == "browser_sessions" || tool == "browser_session_create" {
            "managed_catalog"
        } else if raw_id.is_some() {
            "managed"
        } else if tool.starts_with("browser_external_")
            || fields
                .and_then(|m| m.get("mode"))
                .and_then(serde_json::Value::as_str)
                == Some("external")
            || fields
                .and_then(|m| m.get("page_id"))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|id| id.starts_with("ext_"))
        {
            "legacy_external"
        } else {
            "internal"
        };
        let page_target = if fields
            .and_then(|m| m.get("page_id"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| !id.is_empty())
        {
            "provided"
        } else {
            "omitted"
        };
        let new_tab = match fields.and_then(|m| m.get("new_tab")) {
            Some(serde_json::Value::Bool(true)) => "explicit_true",
            Some(serde_json::Value::Bool(false)) => "explicit_false",
            Some(_) => "invalid",
            None => "unspecified",
        };
        Self {
            telemetry,
            page_target,
            new_tab,
            call_id: Uuid::new_v4().simple().to_string(),
            route,
            session_id,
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

    #[test]
    fn trace_routes_are_derived_only_from_bounded_protocol_selectors() {
        let telemetry = Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-playwright".into(),
            scope: "playwright".into(),
            namespace: "test".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap();
        let make = |name, args: serde_json::Value| {
            let request =
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
            Flow::from_request(telemetry.clone(), &request, name)
        };
        let internal = make(
            "browser_pages",
            json!({"url":"https://sensitive.example/private"}),
        );
        assert_eq!(internal.route, "internal");
        assert_eq!(internal.session_id, "");
        let legacy = make("browser_connect", json!({"mode":"external"}));
        assert_eq!(legacy.route, "legacy_external");
        let managed = make(
            "browser_open",
            json!({"session_id":"bs_example","url":"https://private.example/"}),
        );
        assert_eq!(managed.route, "managed");
        assert_eq!(managed.session_id, "bs_example");
        assert!(
            !format!("{}{}{}", managed.call_id, managed.route, managed.session_id)
                .contains("private.example")
        );
        let malformed = make("browser_connect", json!({"session_id":"bs_\nsecret"}));
        assert!(malformed.session_id.is_empty());
    }
}
