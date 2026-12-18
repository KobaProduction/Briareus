//! Redact before slicing; character-based cursors are not byte offsets.
use briareus_hand_core::HandError;
use regex::{Captures, Regex};
use serde_json::{Value, json};
use std::sync::LazyLock;

const REDACTED: &str = "<redacted>";
static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
    r"(?is)-----BEGIN [^-\r\n]*PRIVATE KEY-----.*?-----END [^-\r\n]*PRIVATE KEY-----",
    r#"(?im)(\b[\w-]*(?:token|password|secret|credential|api_key|private_key)\s*[:=]\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s&;,]+)"#,
    r"(?i)(\bauthorization\s*[:=]\s*)(?:bearer\s+)?[^\s,;]+",
    r"(?i)(\b(?:private-token|job-token)\s*[:=]\s*)[^\s,;]+",
    r"(?i)(\bBearer\s+)[^\s,;]+",
    r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b",
    r"(?i)([a-z][a-z0-9+.-]*://)[^/\s@]+@",
].into_iter().map(|p| Regex::new(p).unwrap()).collect()
});

pub fn validate(offset: Option<i64>, max: i64) -> Result<(), HandError> {
    if offset.is_some_and(|n| n < 0) {
        return Err(HandError::Invalid("offset must be >= 0".into()));
    }
    if !(1..=100_000).contains(&max) {
        return Err(HandError::Invalid(
            "max_chars must be between 1 and 100000".into(),
        ));
    }
    Ok(())
}

fn absent_logs(raw: &Value) -> Value {
    let reason = if raw.get("logs").is_none() {
        "not_returned"
    } else {
        "null"
    };
    json!({"logs_available":false,"logs":null,"reason":reason,
        "hint":"Coolify may omit logs without read:sensitive or root; this does not prove the journal is absent on the server."})
}

fn log_entry(row: &Value) -> Result<String, HandError> {
    let output = row["output"].as_str().ok_or_else(|| {
        HandError::Invalid("Coolify deployment log entry.output must be a string".into())
    })?;
    let prefix = ["timestamp", "type"]
        .iter()
        .filter_map(|key| row[*key].as_str())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(format!("{prefix} {output}").trim().to_owned())
}

fn log_text(value: &Value) -> Result<String, HandError> {
    if let Some(text) = value.as_str() {
        if text.trim_start().starts_with('[')
            && let Ok(decoded) = serde_json::from_str::<Value>(text)
        {
            return log_text(&decoded);
        }
        return Ok(text.to_owned());
    }
    value
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .map(log_entry)
        .collect::<Result<Vec<_>, _>>()
        .map(|lines| lines.join("\n"))
}

fn redact(text: &str, credential: &str) -> String {
    let mut redacted = if credential.is_empty() {
        text.to_owned()
    } else {
        text.replace(credential, REDACTED)
    };
    for (index, pattern) in PATTERNS.iter().enumerate() {
        redacted = pattern
            .replace_all(&redacted, |captures: &Captures| {
                let prefix = captures.get(1).map_or("", |capture| capture.as_str());
                let suffix = if index == PATTERNS.len() - 1 { "@" } else { "" };
                format!("{prefix}{REDACTED}{suffix}")
            })
            .into_owned();
    }
    redacted
}

fn page_redacted(text: &str, offset: Option<i64>, max: i64) -> Value {
    let chars: Vec<char> = text.chars().collect();
    let count = chars.len();
    let start = offset.map_or(count.saturating_sub(max as usize), |o| {
        (o as usize).min(count)
    });
    let end = (start + max as usize).min(count);
    let output: String = chars[start..end].iter().collect();
    json!({"logs_available":true,"logs":output,"offset":start,
        "next_offset":if end<count {Some(end)} else {None},
        "total_chars":count,"truncated":start>0||end<count,"redaction":"best_effort"})
}

pub fn page(
    raw: &Value,
    credential: &str,
    offset: Option<i64>,
    max: i64,
) -> Result<Value, HandError> {
    validate(offset, max)?;
    let Some(value) = raw.get("logs").filter(|value| !value.is_null()) else {
        return Ok(absent_logs(raw));
    };
    let text = log_text(value)?;
    Ok(page_redacted(&redact(&text, credential), offset, max))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redact_before_pagination() {
        let input = json!({"logs":"API_TOKEN=\"with spaces\"\nAuthorization: Bearer synthetic-value\nhttps://user:pass@example.test\nfixture-secret\nошибка 🚀"});
        let value = page(&input, "fixture-secret", Some(0), 10000).unwrap();
        assert_synthetic_secrets_redacted(value["logs"].as_str().unwrap());
        assert_eq!(
            page(&input, "fixture-secret", None, 1).unwrap()["logs"],
            "🚀"
        );
        assert_eq!(
            page(&json!({}), "", None, 1).unwrap()["reason"],
            "not_returned"
        );
        assert!(page(&input, "", Some(-1), 100).is_err());
    }

    fn assert_synthetic_secrets_redacted(logs: &str) {
        for secret in [
            "with spaces",
            "synthetic-value",
            "user:pass",
            "fixture-secret",
        ] {
            assert!(!logs.contains(secret));
        }
    }
}
