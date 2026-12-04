//! Native query inputs adapted from upstream tools/prometheus.go and tools/loki.go.
//! Briareus keeps bounded Grafana frames until the upstream result converters are ported.
use crate::grafana::{GrafanaApi, MetricQuery, invalid};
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

pub(crate) fn parse_time(input: &str, now: i64) -> Result<i64, HandError> {
    if input == "now" {
        return Ok(now);
    }
    if let Some(mut tail) = input.strip_prefix("now-") {
        let mut millis = 0.0;
        if tail.is_empty() {
            return Err(invalid("missing relative duration"));
        }
        while !tail.is_empty() {
            let n = tail
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'.')
                .count();
            if n == 0 {
                return Err(invalid("invalid relative time"));
            }
            let amount = tail[..n]
                .parse::<f64>()
                .map_err(|_| invalid("invalid relative duration"))?;
            tail = &tail[n..];
            let (unit, multiplier) = [
                ("ms", 1.0),
                ("us", 0.001),
                ("µs", 0.001),
                ("ns", 0.000001),
                ("s", 1000.0),
                ("m", 60_000.0),
                ("h", 3_600_000.0),
                ("d", 86_400_000.0),
            ]
            .into_iter()
            .find(|(u, _)| tail.starts_with(u))
            .ok_or_else(|| invalid("invalid relative duration unit"))?;
            millis += amount * multiplier;
            if !millis.is_finite() || millis > 31.0 * DAY_MS as f64 {
                return Err(invalid("relative time exceeds 31 days"));
            }
            tail = &tail[unit.len()..];
        }
        return now
            .checked_sub(millis as i64)
            .ok_or_else(|| invalid("invalid relative time"));
    }
    chrono::DateTime::parse_from_rfc3339(input)
        .map(|d| d.timestamp_millis())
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
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn prometheus_query(&self, p: &PrometheusQuery) -> Result<Value, HandError> {
        let now = chrono::Utc::now().timestamp_millis();
        let end = parse_time(p.end_time.as_deref().unwrap_or("now"), now)?;
        let instant = is_instant(&p.query_type)?;
        let (start, step) = if instant {
            (end - 1000, None)
        } else {
            let start = parse_time(
                p.start_time
                    .as_deref()
                    .ok_or_else(|| invalid("range queries require startTime"))?,
                now,
            )?;
            let step = step(p.step_seconds)?
                .ok_or_else(|| invalid("range queries require stepSeconds"))?;
            (start, Some(step))
        };
        self.query(
            &MetricQuery {
                account_id: p.account_id.clone(),
                datasource_uid: p.datasource_uid.clone(),
                expression: p.expr.clone(),
                start_ms: start,
                end_ms: end,
                max_points: 1000,
                instant,
                step_ms: step,
                direction: None,
            },
            "prometheus",
        )
        .await
    }
    pub async fn loki_query(&self, p: &LokiQuery) -> Result<Value, HandError> {
        let now = chrono::Utc::now().timestamp_millis();
        let end = parse_time(p.end.as_deref().unwrap_or("now"), now)?;
        let start = match &p.start {
            Some(v) => parse_time(v, now)?,
            None => end - 3_600_000,
        };
        if !matches!(p.direction.as_str(), "forward" | "backward") {
            return Err(invalid("invalid Loki direction"));
        }
        self.query(
            &MetricQuery {
                account_id: p.account_id.clone(),
                datasource_uid: p.datasource_uid.clone(),
                expression: p.logql.clone(),
                start_ms: start,
                end_ms: end,
                max_points: p.limit,
                instant: is_instant(&p.query_type)?,
                step_ms: step(p.step_seconds)?,
                direction: Some(p.direction.clone()),
            },
            "loki",
        )
        .await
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
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn loki_stats(&self, p: &LokiStats, patterns: bool) -> Result<Value, HandError> {
        let selector = p.logql.trim();
        if !selector.starts_with('{') || !selector.ends_with('}') || selector.len() > 4096 {
            return Err(invalid("expected a bounded Loki stream selector"));
        }
        let now = chrono::Utc::now().timestamp_millis();
        let end = parse_time(p.end.as_deref().unwrap_or("now"), now)?;
        let start = match &p.start {
            Some(v) => parse_time(v, now)?,
            None => end - 3_600_000,
        };
        let delta = end
            .checked_sub(start)
            .ok_or_else(|| invalid("invalid time window"))?;
        if start <= 0 || !(1..=DAY_MS).contains(&delta) {
            return Err(invalid("Loki stats/patterns window must be <= 24h"));
        }
        // Pattern queries do not have upstream cost guardrails ported yet;
        // impose a smaller time budget instead of claiming cost parity.
        if patterns && delta > 3_600_000 {
            return Err(invalid("pattern query window must be <= 1h"));
        }
        let a = (i128::from(start) * 1_000_000).to_string();
        let b = (i128::from(end) * 1_000_000).to_string();
        let mut q = vec![("query", selector), ("start", &a), ("end", &b)];
        if let Some(s) = &p.step {
            if !patterns || s.len() > 32 {
                return Err(invalid("invalid pattern step"));
            }
            q.push(("step", s));
        }
        let route = if patterns {
            vec!["loki", "api", "v1", "patterns"]
        } else {
            vec!["loki", "api", "v1", "index", "stats"]
        };
        let data = self
            .datasource_read(&p.account_id, &p.datasource_uid, "loki", &route, &q)
            .await?;
        if patterns {
            Ok(data
                .get("data")
                .cloned()
                .ok_or(HandError::InvalidResponse)?)
        } else {
            Ok(data)
        }
    }
}
