//! Capture the MCP envelope without any per-Hand schema or HTTP credentials.
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)(authorization|cookie|password|passwd|passphrase|secret|token|apikey|privatekey|credential|sessionid|accesskey|^pwd$|^auth$|^headers$|^signature$|^meta$|^jwt$|^authorizationheader$)"
).unwrap()
});
static INLINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)(?:authorization|(?:set-)?cookie|x-api-key)\s*:\s*[^\r\n]*|(?:bearer|basic)\s+[^\s,;"']+|(?:authorization|cookie|password|passwd|passphrase|secret|token|api[_-]?key|private[_-]?key|credential|session[_-]?id|access[_-]?key|pwd)\b["']?\s*[:=]\s*(?:"[^"]*"|'[^']*'|[^\s,;]+)|(?:gh[pousr]_|github_pat_|sk-)[a-zA-Z0-9_-]{12,}|[a-z][a-z0-9+.-]*://[^\s/:]+:[^\s@]+@"#
).unwrap()
});

pub(super) fn clean(mut value: Value) -> Value {
    scrub(&mut value, 0);
    value
}

fn scrub(value: &mut Value, depth: usize) {
    if depth >= 96 {
        *value = Value::String("[depth limit]".into());
        return;
    }
    match value {
        Value::Array(values) => {
            for v in values {
                scrub(v, depth + 1);
            }
        }
        Value::Object(object) => scrub_object(object, depth),
        Value::String(text) => scrub_string(text, depth),
        _ => {}
    }
}

fn scrub_object(object: &mut serde_json::Map<String, Value>, depth: usize) {
    for (key, v) in object {
        let key = key.replace(['-', '_', '.', ' '], "");
        if FIELD.is_match(&key) {
            *v = Value::String("[redacted]".into());
        } else {
            scrub(v, depth + 1);
        }
    }
}

fn scrub_string(text: &mut String, depth: usize) {
    if text.contains("PRIVATE KEY-----") {
        *text = "[redacted]".into();
    } else if text.trim_start().starts_with(['{', '['])
        && let Ok(mut inner) = serde_json::from_str::<Value>(text)
    {
        scrub(&mut inner, depth + 1);
        *text = inner.to_string();
    } else if let std::borrow::Cow::Owned(masked) = INLINE.replace_all(text, "[redacted]") {
        *text = masked;
    }
}

fn parse_response(bytes: &[u8], id: &Value) -> Option<Value> {
    let v = serde_json::from_slice::<Value>(bytes).ok()?;
    (v["jsonrpc"] == "2.0"
        && v.get("id") == Some(id)
        && (v.get("result").is_some() ^ v.get("error").is_some()))
    .then_some(v)
}

pub(super) fn response(bytes: &[u8], id: &Value, sse: bool) -> Option<Value> {
    let parse = |bytes: &[u8]| parse_response(bytes, id);
    if !sse {
        return parse(bytes).map(clean);
    }
    let text = std::str::from_utf8(bytes)
        .ok()?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut matched = None;
    for block in text.split("\n\n") {
        let body = super::detail_projection::event_data(block);
        if let Some(v) = parse(body.as_bytes())
            && matched.replace(v).is_some()
        {
            return None;
        }
    }
    matched.map(clean)
}

#[cfg(test)]
mod tests {
    #[test]
    fn history_header_values_are_fully_masked() {
        let v = super::clean(
            serde_json::json!({"text":"Authorization: Bearer DEMO_VALUE\nCookie: a=1; b=DEMO_VALUE\nordinary output","nested":{"apiKey":"DEMO_VALUE"}}),
        );
        assert!(!v.to_string().contains("DEMO_VALUE"));
        assert!(v.to_string().contains("ordinary output"));
    }
}
