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
const AGENT_FAMILIES: &[&str] = &["chromium", "other"];
const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
const CONNECTION_STATES: &[&str] = &[
    "idle",
    "connecting",
    "connected",
    "reconnecting",
    "disconnected",
    "error",
    "forbidden",
    "authorization_expired",
];
const REALTIME_TOPICS: &[&str] = &[
    "gateway.calls",
    "management.events",
    "system.metrics",
    "system.notifications",
    "browser.runtime",
    "browser.operator",
];
const TRANSPORTS: &[&str] = &["websocket", "sse", "mock"];
const ERROR_TYPES: &[&str] = &[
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
];
const COLOR_SCHEMES: &[&str] = &["system", "light", "dark"];

fn categories(key: &str) -> &'static [&'static str] {
    match key {
        "user_agent_family" => AGENT_FAMILIES,
        "method" => HTTP_METHODS,
        "state" => CONNECTION_STATES,
        "topic" => REALTIME_TOPICS,
        "transport" => TRANSPORTS,
        "error_type" => ERROR_TYPES,
        "color_scheme" => COLOR_SCHEMES,
        _ => &[],
    }
}

fn duration(value: f64) -> bool {
    value.is_finite() && (0.0..=1e9).contains(&value)
}

fn language_family(value: &str) -> &'static str {
    match value
        .split('-')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "ru" => "ru",
        "en" => "en",
        _ => "other",
    }
}

fn string_attribute(key: &str, value: &str) -> Option<Value> {
    let safe = match key {
        "language" => language_family(value).to_owned(),
        "path" => api_path(value),
        "page" => route(value).into(),
        _ if categories(key).contains(&value) => value.into(),
        _ => return None,
    };
    Some(Value::String(safe))
}

fn numeric_attribute(key: &str, value: &Value) -> Option<Value> {
    let valid = match key {
        "status" => value
            .as_i64()
            .is_some_and(|number| (100..=599).contains(&number)),
        "width" | "height" => value
            .as_i64()
            .is_some_and(|number| (1..=16384).contains(&number)),
        "duration_ms" => value.as_f64().is_some_and(duration),
        _ => false,
    };
    valid.then(|| value.clone())
}

fn attribute(key: &str, value: &Value) -> Option<Value> {
    match value.as_str() {
        Some(text) => string_attribute(key, text),
        None => numeric_attribute(key, value),
    }
}

fn occurred_at(value: &str) -> Result<String, ApiError> {
    value
        .parse::<DateTime<Utc>>()
        .map_err(|_| ApiError::bad("invalid telemetry timestamp"))
        .map(|timestamp| timestamp.to_rfc3339())
}

fn allowed_attributes(event: &Event) -> std::collections::BTreeMap<String, Value> {
    event
        .attributes
        .iter()
        .filter_map(|(key, value)| attribute(key, value).map(|safe| (key.clone(), safe)))
        .collect()
}

pub(super) fn sanitize(event: &mut Event) -> Result<(), ApiError> {
    if !NAMES.contains(&event.name.as_str()) {
        event.name = "frontend.other".into();
    }
    event.route = route(&event.route).into();
    event.id = uuid::Uuid::parse_str(&event.id)
        .unwrap_or_else(|_| uuid::Uuid::new_v4())
        .to_string();
    event.occurred_at = occurred_at(&event.occurred_at)?;
    event.duration_ms = event
        .duration_ms
        .filter(|duration_ms| duration(*duration_ms));
    event.attributes = allowed_attributes(event);
    Ok(())
}
