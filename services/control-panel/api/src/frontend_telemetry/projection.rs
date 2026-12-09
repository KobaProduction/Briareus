use super::{ApiError, Event, Value};
use chrono::{DateTime, Utc};

const NAMES: &[&str] = &[
    "app.start",
    "window.error",
    "unhandledrejection",
    "api.network_error",
    "api.request",
    "realtime.sse_decode",
    "realtime.decode",
    "realtime.handler",
    "realtime.websocket",
    "navigation",
    "browser.connect",
    "browser.viewport_change",
    "browser.viewport_change_failed",
    "browser.theme_change",
    "browser.theme_change_failed",
];
const ROUTES: &[&str] = &[
    "dashboard",
    "calls",
    "connections",
    "settings",
    "services",
    "server",
    "files",
    "terminal",
    "browser",
    "git",
    "observability",
    "analysis",
];
const API_PATHS: &[&str] = &[
    "identity",
    "bootstrap",
    "dashboard",
    "accounts",
    "calls",
    "files",
    "terminal",
    "analysis",
    "browser",
    "settings",
    "realtime",
    "telemetry",
];
fn route(value: &str) -> &str {
    let root = value
        .trim_start_matches('#')
        .split('/')
        .next()
        .unwrap_or("");
    if ROUTES.contains(&root) {
        root
    } else if matches!(value, "/admin" | "/admin/") {
        "dashboard"
    } else {
        "other"
    }
}
fn api_path(value: &str) -> String {
    let root = value
        .strip_prefix("/api/")
        .and_then(|v| v.split('/').next())
        .unwrap_or("");
    if API_PATHS.contains(&root) {
        format!("/api/{root}")
    } else {
        "other".into()
    }
}
fn categories(key: &str) -> &'static [&'static str] {
    match key {
        "user_agent_family" => &["chromium", "other"],
        "method" => &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"],
        "state" => &[
            "idle",
            "connecting",
            "connected",
            "reconnecting",
            "disconnected",
            "error",
            "forbidden",
            "authorization_expired",
        ],
        "topic" => &[
            "mcp.calls",
            "gateway.calls",
            "management.events",
            "system.metrics",
            "system.notifications",
            "browser.runtime",
            "browser.operator",
        ],
        "transport" => &["websocket", "sse", "mock"],
        "error_type" => &[
            "Error",
            "TypeError",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "DOMException",
            "AbortError",
            "ControlPanelApiError",
            "IdentityError",
            "unknown",
        ],
        "color_scheme" => &["system", "light", "dark"],
        _ => &[],
    }
}
fn duration(value: f64) -> bool {
    value.is_finite() && (0.0..=1e9).contains(&value)
}
fn attribute(key: &str, value: &Value) -> Option<Value> {
    if let Some(text) = value.as_str() {
        let safe = match key {
            "language" => match text
                .split('-')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "ru" => "ru".into(),
                "en" => "en".into(),
                _ => "other".into(),
            },
            "path" => api_path(text),
            "page" => route(text).into(),
            _ if categories(key).contains(&text) => text.into(),
            _ => return None,
        };
        return Some(Value::String(safe));
    }
    let valid = match key {
        "status" => value.as_i64().is_some_and(|v| (100..=599).contains(&v)),
        "width" | "height" => value.as_i64().is_some_and(|v| (1..=16384).contains(&v)),
        "duration_ms" => value.as_f64().is_some_and(duration),
        _ => false,
    };
    valid.then(|| value.clone())
}

pub(super) fn sanitize(event: &mut Event) -> Result<(), ApiError> {
    if !NAMES.contains(&event.name.as_str()) {
        event.name = "frontend.other".into();
    }
    event.route = route(&event.route).into();
    event.id = uuid::Uuid::parse_str(&event.id)
        .unwrap_or_else(|_| uuid::Uuid::new_v4())
        .to_string();
    event.occurred_at = event
        .occurred_at
        .parse::<DateTime<Utc>>()
        .map_err(|_| ApiError::bad("invalid telemetry timestamp"))?
        .to_rfc3339();
    event.duration_ms = event.duration_ms.filter(|v| duration(*v));
    event.attributes = event
        .attributes
        .iter()
        .filter_map(|(key, value)| attribute(key, value).map(|safe| (key.clone(), safe)))
        .collect();
    Ok(())
}
