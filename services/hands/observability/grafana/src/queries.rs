//! Native query inputs adapted from upstream tools/prometheus.go and tools/loki.go.
//! Briareus keeps bounded Grafana frames until the upstream result converters are ported.
use crate::grafana::{GrafanaApi, MetricQuery, invalid};
use crate::upstream::{DatasourceKind, DatasourceRead};
use briareus_hand_core::{AccountDirectory, HandError};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
pub struct PrometheusQuery {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    pub expr: String,
    #[serde(rename = "startTime")]
    pub start_time: Option<String>,
    #[serde(rename = "endTime")]
    pub end_time: Option<String>,
    #[serde(rename = "stepSeconds")]
    pub step_seconds: Option<i64>,
    #[serde(default = "range", rename = "queryType")]
    pub query_type: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct LokiQuery {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    pub logql: String,
    #[serde(rename = "startRfc3339")]
    pub start: Option<String>,
    #[serde(rename = "endRfc3339")]
    pub end: Option<String>,
    #[serde(default = "ten")]
    pub limit: u32,
    #[serde(default = "backward")]
    pub direction: String,
    #[serde(default = "range", rename = "queryType")]
    pub query_type: String,
    #[serde(rename = "stepSeconds")]
    pub step_seconds: Option<i64>,
}
fn range() -> String {
    "range".into()
}
fn backward() -> String {
    "backward".into()
}
fn ten() -> u32 {
    10
}
const DAY_MS: i64 = 86_400_000;

const MAX_RELATIVE_MS: f64 = 31.0 * DAY_MS as f64;
const RELATIVE_UNITS: &[(&str, f64)] = &[
    ("ms", 1.0),
    ("us", 0.001),
    ("µs", 0.001),
    ("ns", 0.000001),
    ("s", 1000.0),
    ("m", 60_000.0),
    ("h", 3_600_000.0),
    ("d", 86_400_000.0),
];

fn duration_component(input: &str) -> Result<(f64, &str), HandError> {
    let count = input
        .bytes()
        .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
        .count();
    if count == 0 {
        return Err(invalid("invalid relative time"));
    }
    let amount = input[..count]
        .parse::<f64>()
        .map_err(|_| invalid("invalid relative duration"))?;
    let tail = &input[count..];
    let (unit, multiplier) = RELATIVE_UNITS
        .iter()
        .copied()
        .find(|(unit, _)| tail.starts_with(unit))
        .ok_or_else(|| invalid("invalid relative duration unit"))?;
    Ok((amount * multiplier, &tail[unit.len()..]))
}

fn relative_duration(input: &str) -> Result<i64, HandError> {
    if input.is_empty() {
        return Err(invalid("missing relative duration"));
    }
    let mut remaining = input;
    let mut millis = 0.0;
    while !remaining.is_empty() {
        let (delta, next) = duration_component(remaining)?;
        millis += delta;
        if !millis.is_finite() || millis > MAX_RELATIVE_MS {
            return Err(invalid("relative time exceeds 31 days"));
        }
        remaining = next;
    }
    Ok(millis as i64)
}

pub(crate) fn parse_time(input: &str, now: i64) -> Result<i64, HandError> {
    if input == "now" {
        return Ok(now);
    }
    if let Some(duration) = input.strip_prefix("now-") {
        return now
            .checked_sub(relative_duration(duration)?)
            .ok_or_else(|| invalid("invalid relative time"));
    }
    chrono::DateTime::parse_from_rfc3339(input)
        .map(|date| date.timestamp_millis())
        .map_err(|_| invalid("expected RFC3339 or now-duration"))
}
fn is_instant(value: &str) -> Result<bool, HandError> {
    match value {
        "instant" => Ok(true),
        "range" => Ok(false),
        _ => Err(invalid("queryType must be instant or range")),
    }
}
fn step(value: Option<i64>) -> Result<Option<i64>, HandError> {
    value
        .map(|s| {
            s.checked_mul(1000)
                .filter(|v| *v > 0)
                .ok_or_else(|| invalid("stepSeconds must be positive"))
        })
        .transpose()
}
impl PrometheusQuery {
    fn window(&self, now: i64) -> Result<(i64, i64, bool, Option<i64>), HandError> {
        let end = parse_time(self.end_time.as_deref().unwrap_or("now"), now)?;
        let instant = is_instant(&self.query_type)?;
        if instant {
            return Ok((end - 1000, end, instant, None));
        }
        let start = self
            .start_time
            .as_deref()
            .ok_or_else(|| invalid("range queries require startTime"))?;
        let start = parse_time(start, now)?;
        let step =
            step(self.step_seconds)?.ok_or_else(|| invalid("range queries require stepSeconds"))?;
        Ok((start, end, instant, Some(step)))
    }

    fn request(&self, now: i64) -> Result<MetricQuery, HandError> {
        let (start, end, instant, step) = self.window(now)?;
        Ok(MetricQuery {
            account_id: self.account_id.clone(),
            datasource_uid: self.datasource_uid.clone(),
            expression: self.expr.clone(),
            start_ms: start,
            end_ms: end,
            max_points: 1000,
            instant,
            step_ms: step,
            direction: None,
        })
    }
}

impl LokiQuery {
    fn request(&self, now: i64) -> Result<MetricQuery, HandError> {
        let (start, end) = loki_window(self.start.as_deref(), self.end.as_deref(), now)?;
        if !matches!(self.direction.as_str(), "forward" | "backward") {
            return Err(invalid("invalid Loki direction"));
        }
        Ok(MetricQuery {
            account_id: self.account_id.clone(),
            datasource_uid: self.datasource_uid.clone(),
            expression: self.logql.clone(),
            start_ms: start,
            end_ms: end,
            max_points: self.limit,
            instant: is_instant(&self.query_type)?,
            step_ms: step(self.step_seconds)?,
            direction: Some(self.direction.clone()),
        })
    }
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn prometheus_query(&self, input: &PrometheusQuery) -> Result<Value, HandError> {
        let request = input.request(chrono::Utc::now().timestamp_millis())?;
        self.query(&request, "prometheus").await
    }
    pub async fn loki_query(&self, input: &LokiQuery) -> Result<Value, HandError> {
        let request = input.request(chrono::Utc::now().timestamp_millis())?;
        self.query(&request, "loki").await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_time() {
        let now = 2_000_000_000_000;
        assert_eq!(parse_time("now-2h45m", now).unwrap(), now - 9_900_000);
        assert_eq!(parse_time("now-1.5h", now).unwrap(), now - 5_400_000);
        assert!(parse_time("now-50d", now).is_err());
        assert!(parse_time("now-.", now).is_err());
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct LokiStats {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    pub logql: String,
    #[serde(rename = "startRfc3339")]
    pub start: Option<String>,
    #[serde(rename = "endRfc3339")]
    pub end: Option<String>,
    pub step: Option<String>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LokiView {
    IndexStats,
    Patterns,
}

impl LokiView {
    fn route(&self) -> &'static [&'static str] {
        match self {
            Self::IndexStats => &["loki", "api", "v1", "index", "stats"],
            Self::Patterns => &["loki", "api", "v1", "patterns"],
        }
    }

    fn result(self, data: Value) -> Result<Value, HandError> {
        match self {
            Self::IndexStats => Ok(data),
            Self::Patterns => data.get("data").cloned().ok_or(HandError::InvalidResponse),
        }
    }
}

fn loki_window(start: Option<&str>, end: Option<&str>, now: i64) -> Result<(i64, i64), HandError> {
    let end = parse_time(end.unwrap_or("now"), now)?;
    let start = match start {
        Some(start) => parse_time(start, now)?,
        None => end - 3_600_000,
    };
    Ok((start, end))
}

impl LokiStats {
    fn selector(&self) -> Result<&str, HandError> {
        let selector = self.logql.trim();
        if !selector.starts_with('{') || !selector.ends_with('}') || selector.len() > 4096 {
            return Err(invalid("expected a bounded Loki stream selector"));
        }
        Ok(selector)
    }

    fn window(&self, mode: LokiView, now: i64) -> Result<(i64, i64), HandError> {
        let (start, end) = loki_window(self.start.as_deref(), self.end.as_deref(), now)?;
        let delta = end
            .checked_sub(start)
            .ok_or_else(|| invalid("invalid time window"))?;
        if start <= 0 || !(1..=DAY_MS).contains(&delta) {
            return Err(invalid("Loki stats/patterns window must be <= 24h"));
        }
        if matches!(mode, LokiView::Patterns) && delta > 3_600_000 {
            return Err(invalid("pattern query window must be <= 1h"));
        }
        Ok((start, end))
    }

    fn step(&self, mode: LokiView) -> Result<Option<&str>, HandError> {
        let Some(step) = self.step.as_deref() else {
            return Ok(None);
        };
        if !matches!(mode, LokiView::Patterns) || step.len() > 32 {
            return Err(invalid("invalid pattern step"));
        }
        Ok(Some(step))
    }
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn loki_stats(&self, input: &LokiStats, mode: LokiView) -> Result<Value, HandError> {
        let selector = input.selector()?;
        let (start, end) = input.window(mode, chrono::Utc::now().timestamp_millis())?;
        let from = (i128::from(start) * 1_000_000).to_string();
        let to = (i128::from(end) * 1_000_000).to_string();
        let mut query = vec![("query", selector), ("start", &from), ("end", &to)];
        if let Some(step) = input.step(mode)? {
            query.push(("step", step));
        }
        let response = self
            .datasource_read(
                &input.account_id,
                &input.datasource_uid,
                DatasourceRead::new(DatasourceKind::Loki, mode.route(), &query),
            )
            .await?;
        mode.result(response)
    }
}
