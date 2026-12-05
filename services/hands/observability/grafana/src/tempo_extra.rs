//! Tempo trace-diff and exception sampling adaptations.
use crate::{
    cloud::{range, typed_client},
    grafana::{GrafanaApi, invalid},
};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TraceDiff {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    datasource_uid: String,
    base_trace_id: String,
    compare_trace_id: String,
    base_start: Option<String>,
    base_end: Option<String>,
    compare_start: Option<String>,
    compare_end: Option<String>,
    format: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Exceptions {
    #[serde(rename = "account_id")]
    pub account_id: String,
    datasource_uid: String,
    #[serde(default)]
    query: String,
    start: Option<String>,
    end: Option<String>,
    limit: Option<u32>,
}
fn trace(id: &str, start: Option<&str>, end: Option<&str>) -> Result<Value, HandError> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("trace ID must be 32 hex characters"));
    }
    if start.is_some() != end.is_some() {
        return Err(invalid("provide start and end together"));
    }
    let mut v = json!({"traceID":id});
    if start.is_some() {
        let (a, b) = range(start, end)?;
        v["start"] = json!(
            a.checked_mul(1_000_000)
                .ok_or_else(|| invalid("invalid trace time"))?
        );
        v["end"] = json!(
            b.checked_mul(1_000_000)
                .ok_or_else(|| invalid("invalid trace time"))?
        );
    }
    Ok(v)
}
fn spanset(s: &str) -> Result<String, HandError> {
    let s = s.trim();
    let projection = "select(resource.service.name, event.exception.message, event.exception.type) with(most_recent=true)";
    if s.is_empty() || s == "{}" {
        return Ok(format!("{{ status = error }} | {projection}"));
    }
    let inner = s
        .strip_prefix('{')
        .and_then(|v| v.strip_suffix('}'))
        .ok_or_else(|| invalid("provide a single TraceQL spanset"))?;
    // Reject extra braces and pipelines outside strings; ensure balanced parentheses.
    let mut quoted = false;
    let mut escape = false;
    let mut depth = 0i32;
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if escape {
            escape = false;
            continue;
        }
        if quoted && c == '\\' {
            escape = true;
            continue;
        }
        if c == '"' {
            quoted = !quoted;
            continue;
        }
        if !quoted {
            match c {
                '{' | '}' => return Err(invalid("invalid spanset")),
                '|' if chars.next() != Some('|') => {
                    return Err(invalid("invalid spanset pipeline"));
                }
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth < 0 {
                        return Err(invalid("unbalanced spanset"));
                    }
                }
                _ => {}
            }
        }
    }
    if quoted || escape || depth != 0 || inner.len() > 8192 || inner.contains('`') {
        return Err(invalid("invalid spanset"));
    }
    if inner.trim().is_empty() {
        return Ok(format!("{{ status = error }} | {projection}"));
    }
    Ok(format!("{{ ({inner}) && status = error }} | {projection}"))
}
fn aggregate(v: &Value, limit: u32) -> Result<Value, HandError> {
    let traces = v["traces"].as_array().ok_or(HandError::InvalidResponse)?;
    let mut groups: BTreeMap<(String, String, String), (u64, u64)> = BTreeMap::new();
    let mut omitted = 0u64;
    for t in traces.iter().take(limit as usize) {
        let sets: Vec<_> = if let Some(a) = t["spanSets"].as_array() {
            a.iter().collect()
        } else {
            t.get("spanSet")
                .filter(|s| s.is_object())
                .into_iter()
                .collect()
        };
        for set in sets {
            let spans = set["spans"].as_array().ok_or(HandError::InvalidResponse)?;
            omitted = omitted.saturating_add(
                set["matched"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_sub(spans.len() as u64),
            );
            for span in spans {
                let mut attrs = BTreeMap::new();
                for a in set["attributes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(span["attributes"].as_array().into_iter().flatten())
                {
                    if let (Some(k), Some(val)) = (
                        a["key"].as_str(),
                        a["value"]["stringValue"].as_str().filter(|s| !s.is_empty()),
                    ) {
                        attrs.insert(k, val);
                    }
                }
                let attr = |keys: &[&str]| {
                    keys.iter()
                        .find_map(|k| attrs.get(k).copied())
                        .unwrap_or("")
                };
                let message = attr(&["event.exception.message", "exception.message"])
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if message.is_empty() {
                    continue;
                }
                let service = attr(&["resource.service.name", "service.name"]).to_owned();
                let typ = attr(&["event.exception.type", "exception.type"]);
                let key = (
                    service,
                    if typ.is_empty() {
                        "Unknown".to_owned()
                    } else {
                        typ.to_owned()
                    },
                    message,
                );
                let ts = span["startTimeUnixNano"]
                    .as_u64()
                    .or_else(|| {
                        span["startTimeUnixNano"]
                            .as_str()
                            .and_then(|s| s.parse().ok())
                    })
                    .unwrap_or(0);
                let item = groups.entry(key).or_default();
                item.0 += 1;
                item.1 = item.1.max(ts);
            }
        }
    }
    let mut result: Vec<_> = groups.into_iter().collect();
    result.sort_by_key(|(_, v)| std::cmp::Reverse(v.0));
    let truncated = result.len() > 300 || traces.len() >= limit as usize || omitted > 0;
    Ok(
        json!({"tracesSampled":traces.len().min(limit as usize),"spansOmitted":omitted,"exceptions":result.into_iter().take(300).map(|((service,typ,message),(count,last))|json!({"service":service,"type":typ,"message":message,"occurrences":count,"lastSeenUnixNano":last.to_string()})).collect::<Vec<_>>(),"truncated":truncated,"notes":["Counts are sampled lower bounds; groups use exact normalized whitespace messages, not upstream placeholder grouping."]}),
    )
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn diff_tempo_traces(&self, p: &TraceDiff) -> Result<Value, HandError> {
        let format = p.format.as_deref().unwrap_or("trace-summary-v0-composed");
        if !matches!(
            format,
            "trace-summary-v0-composed" | "trace-summary-v0-native" | "trace-patch-v0"
        ) {
            return Err(invalid("invalid trace diff format"));
        }
        let body = json!({"base":trace(&p.base_trace_id,p.base_start.as_deref(),p.base_end.as_deref())?,"compare":trace(&p.compare_trace_id,p.compare_start.as_deref(),p.compare_end.as_deref())?,"format":format});
        let c = typed_client(self, &p.account_id, &p.datasource_uid, "tempo").await?;
        c.json(
            Method::POST,
            &[
                "api",
                "datasources",
                "proxy",
                "uid",
                &p.datasource_uid,
                "api",
                "v2",
                "traces",
                "diff",
            ],
            &[],
            Some(&body),
        )
        .await
    }
    pub async fn query_tempo_exceptions(&self, p: &Exceptions) -> Result<Value, HandError> {
        let n = p.limit.unwrap_or(300);
        if !(1..=300).contains(&n) {
            return Err(invalid("limit must be 1..300"));
        }
        let q = spanset(&p.query)?;
        let (a, b) = range(p.start.as_deref(), p.end.as_deref())?;
        let data = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "tempo",
                &["api", "search"],
                &[
                    ("q", &q),
                    ("limit", &n.to_string()),
                    ("spss", "100"),
                    ("start", &(a / 1000).to_string()),
                    ("end", &(b / 1000).to_string()),
                ],
            )
            .await?;
        aggregate(&data, n)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exception_query() {
        assert!(
            spanset("{ resource.service.name = \"app\" }")
                .unwrap()
                .contains("&& status = error")
        );
        assert!(spanset("{ a = 1 } | count()").is_err());
        assert!(spanset("{ ) || true }").is_err());
    }
}
