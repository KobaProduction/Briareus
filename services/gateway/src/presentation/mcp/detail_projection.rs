//! Retain only safe, typed MCP fields. Never retain free text, unreviewed keys, IDs or credentials.
use serde_json::{Map, Value, json};

const MAX_LOGICAL_ITEMS: usize = 32;

fn pagination(key: &str, value: &Value) -> Option<Value> {
    match key {
        "limit" | "offset" | "page" | "page_size" | "count" | "total" | "returned" => {
            value.as_u64().filter(|n| *n <= 65535).map(Value::from)
        }
        "has_more" | "recursive" | "dry_run" | "skip_ignored_files" | "isError" => {
            value.as_bool().map(Value::from)
        }
        _ => None,
    }
}

fn finite_enum(key: &str, value: &Value) -> Option<Value> {
    let literal = value.as_str()?;
    let allowed: &[&str] = match key {
        "type" => &["text", "image", "audio", "resource", "resource_link"],
        "status" => &[
            "running",
            "stopped",
            "healthy",
            "failed",
            "completed",
            "pending",
        ],
        "order" => &["asc", "desc"],
        _ => return None,
    };
    allowed.contains(&literal).then(|| Value::from(literal))
}

fn safe_fields(value: &Value) -> Option<Value> {
    let fields = value.as_object()?;
    let mut output = Map::new();
    for (key, val) in fields {
        if let Some(v) = pagination(key, val).or_else(|| finite_enum(key, val)) {
            output.insert(key.clone(), v);
        }
    }
    Some(Value::Object(output))
}

pub(super) fn request(value: &Value, tool: &str) -> Value {
    let mut params = json!({"name": tool});
    if let Some(args) = value.pointer("/params/arguments").and_then(safe_fields) {
        params["arguments"] = args;
    }
    json!({"jsonrpc": "2.0", "method": "tools/call", "params": params})
}

fn safe_content(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    let output: Vec<_> = items
        .iter()
        .take(MAX_LOGICAL_ITEMS)
        .filter_map(|v| finite_enum("type", v.get("type")?).map(|t| json!({"type":t})))
        .collect();
    Some(Value::Array(output))
}

fn structured_result(value: &Value) -> Option<Value> {
    let mut fields = safe_fields(value)?;
    if let Some(result) = value.get("result").and_then(safe_fields) {
        fields["result"] = result;
    }
    Some(fields)
}

fn safe_result(value: &Value) -> Option<Value> {
    let mut output = safe_fields(value)?;
    if let Some(content) = value.get("content").and_then(safe_content) {
        output["content"] = content;
    }
    if let Some(structured) = value.get("structuredContent").and_then(structured_result) {
        output["structuredContent"] = structured;
    }
    Some(output)
}

fn rpc_error(value: &Value) -> Option<Value> {
    let code = value.get("code")?.as_i64()?;
    (-32768..=-32000)
        .contains(&code)
        .then(|| json!({"code":code}))
}

fn response(value: &Value, id: &Value) -> Option<Value> {
    if value.get("jsonrpc")?.as_str()? != "2.0" || value.get("id")? != id {
        return None;
    }
    match (value.get("result"), value.get("error")) {
        (Some(r), None) => Some(json!({"jsonrpc":"2.0", "result":safe_result(r)?})),
        (None, Some(e)) => Some(json!({"jsonrpc":"2.0", "error":rpc_error(e)?})),
        _ => None,
    }
}

pub(super) fn from_json(data: &[u8], id: &Value) -> Option<Value> {
    response(&serde_json::from_slice(data).ok()?, id)
}

pub(super) fn from_sse(data: &[u8], id: &Value) -> Option<Value> {
    let text = std::str::from_utf8(data).ok()?.replace("\r\n", "\n");
    let mut matched = None;
    for block in text.split("\n\n") {
        let body = event_data(block);
        if !body.is_empty()
            && let Some(view) = from_json(body.as_bytes(), id)
            && matched.replace(view).is_some()
        {
            return None;
        }
    }
    matched
}

pub(super) fn event_data(block: &str) -> String {
    block
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|s| s.strip_prefix(' ').unwrap_or(s))
        .collect::<Vec<_>>()
        .join("\n")
}
