//! Tempo trace-diff and exception sampling adaptations.
use crate::upstream::{DatasourceKind, DatasourceRead};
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

fn trace_window(start: Option<&str>, end: Option<&str>) -> Result<Option<(i64, i64)>, HandError> {
    match (start, end) {
        (Some(start), Some(end)) => Ok(Some(range(Some(start), Some(end))?)),
        (None, None) => Ok(None),
        _ => Err(invalid("provide start and end together")),
    }
}

fn trace(id: &str, start: Option<&str>, end: Option<&str>) -> Result<Value, HandError> {
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid("trace ID must be 32 hex characters"));
    }
    let mut trace = json!({"traceID":id});
    if let Some((start, end)) = trace_window(start, end)? {
        trace["start"] = json!(
            start
                .checked_mul(1_000_000)
                .ok_or_else(|| invalid("invalid trace time"))?
        );
        trace["end"] = json!(
            end.checked_mul(1_000_000)
                .ok_or_else(|| invalid("invalid trace time"))?
        );
    }
    Ok(trace)
}
#[derive(Default)]
struct SpansetScanner {
    quoted: bool,
    escape: bool,
    depth: i32,
}

impl SpansetScanner {
    fn consume_quoted(&mut self, character: char) -> bool {
        if self.escape {
            self.escape = false;
            return true;
        }
        if self.quoted && character == '\\' {
            self.escape = true;
            return true;
        }
        if character == '"' {
            self.quoted = !self.quoted;
            return true;
        }
        self.quoted
    }

    fn consume_operator(&mut self, character: char, next: Option<char>) -> Result<bool, HandError> {
        match character {
            '{' | '}' => Err(invalid("invalid spanset")),
            '|' if next != Some('|') => Err(invalid("invalid spanset pipeline")),
            '|' => Ok(true),
            '(' => {
                self.depth += 1;
                Ok(false)
            }
            ')' => {
                self.depth -= 1;
                if self.depth < 0 {
                    Err(invalid("unbalanced spanset"))
                } else {
                    Ok(false)
                }
            }
            _ => Ok(false),
        }
    }

    fn consume(&mut self, character: char, next: Option<char>) -> Result<bool, HandError> {
        if self.consume_quoted(character) {
            return Ok(false);
        }
        self.consume_operator(character, next)
    }

    fn finish(self, inner: &str) -> Result<(), HandError> {
        if self.quoted
            || self.escape
            || self.depth != 0
            || inner.len() > 8192
            || inner.contains('`')
        {
            return Err(invalid("invalid spanset"));
        }
        Ok(())
    }
}

fn validate_spanset_inner(inner: &str) -> Result<(), HandError> {
    let mut scanner = SpansetScanner::default();
    let mut characters = inner.chars().peekable();
    while let Some(character) = characters.next() {
        if scanner.consume(character, characters.peek().copied())? {
            characters.next();
        }
    }
    scanner.finish(inner)
}

fn spanset(input: &str) -> Result<String, HandError> {
    let input = input.trim();
    let projection = "select(resource.service.name, event.exception.message, event.exception.type) with(most_recent=true)";
    if input.is_empty() || input == "{}" {
        return Ok(format!("{{ status = error }} | {projection}"));
    }
    let inner = input
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .ok_or_else(|| invalid("provide a single TraceQL spanset"))?;
    validate_spanset_inner(inner)?;
    if inner.trim().is_empty() {
        return Ok(format!("{{ status = error }} | {projection}"));
    }
    Ok(format!("{{ ({inner}) && status = error }} | {projection}"))
}
type ExceptionGroups = BTreeMap<(String, String, String), (u64, u64)>;

fn trace_span_sets(trace: &Value) -> Vec<&Value> {
    if let Some(sets) = trace["spanSets"].as_array() {
        sets.iter().collect()
    } else {
        trace
            .get("spanSet")
            .filter(|set| set.is_object())
            .into_iter()
            .collect()
    }
}

fn span_attributes<'a>(set: &'a Value, span: &'a Value) -> BTreeMap<&'a str, &'a str> {
    let mut attributes = BTreeMap::new();
    for attribute in set["attributes"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(span["attributes"].as_array().into_iter().flatten())
    {
        if let (Some(key), Some(value)) = (
            attribute["key"].as_str(),
            attribute["value"]["stringValue"]
                .as_str()
                .filter(|value| !value.is_empty()),
        ) {
            attributes.insert(key, value);
        }
    }
    attributes
}

fn attribute_value<'a>(attributes: &BTreeMap<&'a str, &'a str>, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|key| attributes.get(key).copied())
        .unwrap_or("")
}

fn exception_message(attributes: &BTreeMap<&str, &str>) -> String {
    attribute_value(
        attributes,
        &["event.exception.message", "exception.message"],
    )
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
}

fn exception_service(attributes: &BTreeMap<&str, &str>) -> String {
    attribute_value(attributes, &["resource.service.name", "service.name"]).to_owned()
}

fn exception_type(attributes: &BTreeMap<&str, &str>) -> String {
    let kind = attribute_value(attributes, &["event.exception.type", "exception.type"]);
    if kind.is_empty() {
        "Unknown".into()
    } else {
        kind.into()
    }
}

fn exception_key(attributes: &BTreeMap<&str, &str>) -> Option<(String, String, String)> {
    let message = exception_message(attributes);
    if message.is_empty() {
        return None;
    }
    Some((
        exception_service(attributes),
        exception_type(attributes),
        message,
    ))
}

fn span_timestamp(span: &Value) -> u64 {
    span["startTimeUnixNano"]
        .as_u64()
        .or_else(|| {
            span["startTimeUnixNano"]
                .as_str()
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0)
}

fn record_exception(groups: &mut ExceptionGroups, span: &Value, attributes: &BTreeMap<&str, &str>) {
    if let Some(key) = exception_key(attributes) {
        let item = groups.entry(key).or_default();
        item.0 += 1;
        item.1 = item.1.max(span_timestamp(span));
    }
}

fn aggregate_span_set(set: &Value, groups: &mut ExceptionGroups) -> Result<u64, HandError> {
    let spans = set["spans"].as_array().ok_or(HandError::InvalidResponse)?;
    let omitted = set["matched"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(spans.len() as u64);
    for span in spans {
        let attributes = span_attributes(set, span);
        record_exception(groups, span, &attributes);
    }
    Ok(omitted)
}

fn aggregate_trace(trace: &Value, groups: &mut ExceptionGroups) -> Result<u64, HandError> {
    let mut omitted = 0u64;
    for set in trace_span_sets(trace) {
        omitted = omitted.saturating_add(aggregate_span_set(set, groups)?);
    }
    Ok(omitted)
}

fn exception_summary(traces: &[Value], limit: u32, omitted: u64, groups: ExceptionGroups) -> Value {
    let mut result: Vec<_> = groups.into_iter().collect();
    result.sort_by_key(|(_, values)| std::cmp::Reverse(values.0));
    let truncated = result.len() > 300 || traces.len() >= limit as usize || omitted > 0;
    json!({
        "tracesSampled": traces.len().min(limit as usize),
        "spansOmitted": omitted,
        "exceptions": result.into_iter().take(300).map(
            |((service, kind, message), (count, last))| json!({
                "service":service,"type":kind,"message":message,
                "occurrences":count,"lastSeenUnixNano":last.to_string()
            })
        ).collect::<Vec<_>>(),
        "truncated": truncated,
        "notes": ["Counts are sampled lower bounds; groups use exact normalized whitespace messages, not upstream placeholder grouping."]
    })
}

fn aggregate(v: &Value, limit: u32) -> Result<Value, HandError> {
    let traces = v["traces"].as_array().ok_or(HandError::InvalidResponse)?;
    let mut groups = ExceptionGroups::new();
    let mut omitted = 0u64;
    for trace in traces.iter().take(limit as usize) {
        omitted = omitted.saturating_add(aggregate_trace(trace, &mut groups)?);
    }
    Ok(exception_summary(traces, limit, omitted, groups))
}
fn trace_diff_body(p: &TraceDiff) -> Result<Value, HandError> {
    let format = p.format.as_deref().unwrap_or("trace-summary-v0-composed");
    if !matches!(
        format,
        "trace-summary-v0-composed" | "trace-summary-v0-native" | "trace-patch-v0"
    ) {
        return Err(invalid("invalid trace diff format"));
    }
    Ok(json!({
        "base":trace(&p.base_trace_id,p.base_start.as_deref(),p.base_end.as_deref())?,
        "compare":trace(&p.compare_trace_id,p.compare_start.as_deref(),p.compare_end.as_deref())?,
        "format":format
    }))
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn diff_tempo_traces(&self, p: &TraceDiff) -> Result<Value, HandError> {
        let body = trace_diff_body(p)?;
        let c = typed_client(self, &p.account_id, &p.datasource_uid, "tempo").await?;
        let path = [
            "api",
            "datasources",
            "proxy",
            "uid",
            p.datasource_uid.as_str(),
            "api",
            "v2",
            "traces",
            "diff",
        ];
        c.json(Method::POST, &path, &[], Some(&body)).await
    }
    pub async fn query_tempo_exceptions(&self, p: &Exceptions) -> Result<Value, HandError> {
        let n = p.limit.unwrap_or(300);
        if !(1..=300).contains(&n) {
            return Err(invalid("limit must be 1..300"));
        }
        let data = self.search_tempo_exception_sample(p, n).await?;
        aggregate(&data, n)
    }

    async fn search_tempo_exception_sample(
        &self,
        p: &Exceptions,
        limit: u32,
    ) -> Result<Value, HandError> {
        let q = spanset(&p.query)?;
        let (a, b) = range(p.start.as_deref(), p.end.as_deref())?;
        let limit = limit.to_string();
        let start = (a / 1000).to_string();
        let end = (b / 1000).to_string();
        let query = [
            ("q", q.as_str()),
            ("limit", limit.as_str()),
            ("spss", "100"),
            ("start", start.as_str()),
            ("end", end.as_str()),
        ];
        let read = DatasourceRead::new(DatasourceKind::Tempo, &["api", "search"], &query);
        self.datasource_read(&p.account_id, &p.datasource_uid, read)
            .await
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn exception_span(message: &str, timestamp: Value) -> Value {
        json!({
            "startTimeUnixNano":timestamp,
            "attributes":[{"key":"event.exception.message","value":{"stringValue":message}}]
        })
    }

    fn api_exception_set() -> Value {
        json!({
            "matched":3,
            "attributes":[
                {"key":"resource.service.name","value":{"stringValue":"api"}},
                {"key":"event.exception.type","value":{"stringValue":"Timeout"}}
            ],
            "spans":[
                exception_span(" request   timed out ", json!("10")),
                exception_span("request timed out", json!(20))
            ]
        })
    }

    fn worker_exception_trace() -> Value {
        json!({
            "spanSet":{
                "matched":1,
                "attributes":[{"key":"resource.service.name","value":{"stringValue":"worker"}}],
                "spans":[exception_span("panic", json!(30))]
            }
        })
    }

    fn exception_fixture() -> Value {
        json!({"traces":[{"spanSets":[api_exception_set()]},worker_exception_trace()]})
    }

    #[test]
    fn aggregate_groups_normalized_spans_and_reports_omissions() {
        let result = aggregate(&exception_fixture(), 2).unwrap();
        assert_eq!(result["tracesSampled"], 2);
        assert_eq!(result["spansOmitted"], 1);
        assert_eq!(result["exceptions"][0]["occurrences"], 2);
        assert_eq!(result["exceptions"][0]["lastSeenUnixNano"], "20");
        assert_eq!(result["exceptions"][1]["type"], "Unknown");
        assert_eq!(result["truncated"], true);
    }

    #[test]
    fn spanset_scanner_keeps_quoted_operators_and_rejects_unbalanced_input() {
        assert!(spanset(r#"{ name = "api | worker" && note = "escaped \" quote" }"#).is_ok());
        assert!(spanset("{ a = 1 || b = 2 }").is_ok());
        assert!(spanset("{ a = 1 | count() }").is_err());
        assert!(spanset("{ a = (1 }").is_err());
        assert!(spanset("{ a = 1 } trailing").is_err());
    }

    #[test]
    fn trace_request_requires_hex_identity_and_complete_time_window() {
        let id = "a".repeat(32);
        assert!(trace("invalid", None, None).is_err());
        assert!(trace(&id, Some("1000"), None).is_err());
        let request = trace(&id, Some("1000"), Some("2000")).unwrap();
        assert_eq!(request["traceID"], id);
        assert!(request["start"].as_i64().unwrap() < request["end"].as_i64().unwrap());
    }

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
