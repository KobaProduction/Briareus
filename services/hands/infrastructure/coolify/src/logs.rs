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

pub fn page(
    raw: &Value,
    credential: &str,
    offset: Option<i64>,
    max: i64,
) -> Result<Value, HandError> {
    validate(offset, max)?;
    let Some(value) = raw.get("logs").filter(|v| !v.is_null()) else {
        return Ok(
            json!({"logs_available":false,"logs":null,"reason":if raw.get("logs").is_none() {"not_returned"} else {"null"},"hint":"Coolify may omit logs without read:sensitive or root; this does not prove the journal is absent on the server."}),
        );
    };
    let decoded;
    let value = if let Some(s) = value.as_str().filter(|s| s.trim_start().starts_with('[')) {
        decoded = serde_json::from_str::<Value>(s).ok();
        decoded.as_ref().unwrap_or(value)
    } else {
        value
    };
    let mut text = if let Some(s) = value.as_str() {
        s.to_owned()
    } else {
        let rows = value.as_array().ok_or(HandError::InvalidResponse)?;
        rows.iter()
            .map(|r| {
                let output = r["output"].as_str().ok_or_else(|| {
                    HandError::Invalid(
                        "Coolify deployment log entry.output must be a string".into(),
                    )
                })?;
                let prefix = ["timestamp", "type"]
                    .iter()
                    .filter_map(|k| r[k].as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                Ok(format!("{prefix} {output}").trim().to_owned())
            })
            .collect::<Result<Vec<_>, HandError>>()?
            .join("\n")
    };
    if !credential.is_empty() {
        text = text.replace(credential, REDACTED);
    }
    for (i, p) in PATTERNS.iter().enumerate() {
        text = p
            .replace_all(&text, |c: &Captures| {
                format!(
                    "{}{REDACTED}{}",
                    c.get(1).map_or("", |m| m.as_str()),
                    if i == PATTERNS.len() - 1 { "@" } else { "" }
                )
            })
            .into_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let start = offset.map_or(n.saturating_sub(max as usize), |o| (o as usize).min(n));
    let end = (start + max as usize).min(n);
    let output: String = chars[start..end].iter().collect();
    Ok(
        json!({"logs_available":true,"logs":output,"offset":start,"next_offset":if end<n {Some(end)} else {None},"total_chars":n,"truncated":start>0||end<n,"redaction":"best_effort"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redact_before_pagination() {
        let input = json!({"logs":"API_TOKEN=\"with spaces\"\nAuthorization: Bearer synthetic-value\nhttps://user:pass@example.test\nfixture-secret\nошибка 🚀"});
        let value = page(&input, "fixture-secret", Some(0), 10000).unwrap();
        let s = value["logs"].as_str().unwrap();
        for secret in [
            "with spaces",
            "synthetic-value",
            "user:pass",
            "fixture-secret",
        ] {
            assert!(!s.contains(secret));
        }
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
}
