//! Graphite tools adapted from upstream tools/graphite.go.
use crate::{
    grafana::{GrafanaApi, invalid, uid, validate_query_result},
    queries::parse_time,
};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GraphiteQuery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub target: String,
    pub from: Option<String>,
    pub until: Option<String>,
    #[serde(default = "max_points")]
    pub max_data_points: u32,
}
fn max_points() -> u32 {
    1000
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GraphiteMetrics {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    #[serde(default = "wildcard")]
    pub query: String,
}
fn wildcard() -> String {
    "*".into()
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GraphiteTags {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    #[serde(default)]
    pub prefix: String,
}
#[derive(Serialize)]
struct Point {
    value: Option<f64>,
    timestamp: i64,
}
#[derive(Serialize)]
struct Series {
    target: String,
    tags: Value,
    datapoints: Vec<Point>,
}
fn graphite_time(value: &str, now: i64) -> Result<i64, HandError> {
    if value.len() > 128 {
        return Err(invalid("invalid Graphite time"));
    }
    if value.len() == 8
        && let Ok(d) = chrono::NaiveDate::parse_from_str(value, "%Y%m%d")
    {
        return Ok(d
            .and_hms_opt(0, 0, 0)
            .ok_or(HandError::InvalidResponse)?
            .and_utc()
            .timestamp_millis());
    }
    if let Ok(n) = value.parse::<u64>() {
        return i64::try_from(n)
            .ok()
            .and_then(|n| n.checked_mul(1000))
            .ok_or_else(|| invalid("invalid Unix seconds"));
    }
    if let Some(t) = value.strip_prefix('-') {
        let n = t.bytes().take_while(u8::is_ascii_digit).count();
        let amount = t[..n]
            .parse::<i64>()
            .map_err(|_| invalid("invalid Graphite relative duration"))?;
        let unit = match &t[n..] {
            "s" | "sec" | "seconds" => 1000,
            "m" | "min" | "minutes" => 60_000,
            "h" | "hours" => 3_600_000,
            "d" | "days" => 86_400_000,
            "w" | "weeks" => 604_800_000,
            _ => return Err(invalid("unsupported Graphite relative time unit")),
        };
        return amount
            .checked_mul(unit)
            .and_then(|v| now.checked_sub(v))
            .ok_or_else(|| invalid("invalid Graphite time"));
    }
    parse_time(value, now)
}
fn series_from_frames(data: &Value) -> Result<Vec<Series>, HandError> {
    let frames = data["results"]["A"]["frames"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let mut result = Vec::new();
    let mut total = 0usize;
    for frame in frames {
        let fields = frame["schema"]["fields"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        let columns = frame["data"]["values"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        if fields.len() != columns.len() {
            return Err(HandError::InvalidResponse);
        }
        let Some(t) = fields.iter().position(|f| f["type"] == "time") else {
            continue;
        };
        let times = columns[t].as_array().ok_or(HandError::InvalidResponse)?;
        for (i, f) in fields
            .iter()
            .enumerate()
            .filter(|(_, f)| f["type"] == "number")
        {
            let values = columns[i].as_array().ok_or(HandError::InvalidResponse)?;
            if values.len() != times.len() {
                return Err(HandError::InvalidResponse);
            }
            total = total.saturating_add(values.len());
            if total > 50_000 || result.len() >= 500 {
                return Err(invalid("Graphite result exceeds sample budget"));
            }
            let mut points = Vec::new();
            for (time, value) in times.iter().zip(values) {
                let time = time.as_i64().ok_or(HandError::InvalidResponse)?;
                if !value.is_null() && !value.is_number() {
                    return Err(HandError::InvalidResponse);
                }
                points.push(Point {
                    timestamp: time.div_euclid(1000),
                    value: value.as_f64(),
                });
            }
            result.push(Series {
                target: f["config"]["displayNameFromDS"]
                    .as_str()
                    .or_else(|| f["name"].as_str())
                    .ok_or(HandError::InvalidResponse)?
                    .to_owned(),
                tags: f.get("labels").cloned().unwrap_or_else(|| json!({})),
                datapoints: points,
            });
        }
    }
    Ok(result)
}
fn density(s: &Series) -> Value {
    let points = &s.datapoints;
    let step = points
        .get(1)
        .zip(points.first())
        .and_then(|(a, b)| a.timestamp.checked_sub(b.timestamp))
        .unwrap_or(0)
        .max(0);
    let mut nonnull = 0;
    let mut gap = 0i64;
    let mut longest = 0;
    let mut last = None;
    for p in points {
        if p.value.is_some() {
            nonnull += 1;
            gap = 0;
            last = Some(p.timestamp);
        } else {
            gap += 1;
            longest = longest.max(gap);
        }
    }
    json!({"target":s.target,"fillRatio":if points.is_empty(){0.0}else{nonnull as f64/points.len() as f64},"totalPoints":points.len(),"nonNullPoints":nonnull,"lastSeen":last,"longestGapSec":longest.saturating_mul(step),"estimatedInterval":step})
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn graphite_query(
        &self,
        p: &GraphiteQuery,
        density_only: bool,
    ) -> Result<Value, HandError> {
        uid(&p.datasource_uid)?;
        if p.target.trim().is_empty()
            || p.target.len() > 16384
            || !(1..=1000).contains(&p.max_data_points)
        {
            return Err(invalid("target and 1..1000 maxDataPoints required"));
        }
        let now = chrono::Utc::now().timestamp_millis();
        let from = graphite_time(p.from.as_deref().unwrap_or("-1h"), now)?;
        let to = graphite_time(p.until.as_deref().unwrap_or("now"), now)?;
        if from <= 0
            || to
                .checked_sub(from)
                .is_none_or(|d| !(1..=31 * 86400 * 1000).contains(&d))
        {
            return Err(invalid("invalid or oversized time range"));
        }
        let client = self.client(&p.account_id).await?;
        let ds = client
            .json(
                Method::GET,
                &["api", "datasources", "uid", &p.datasource_uid],
                &[],
                None,
            )
            .await?;
        if ds["type"] != "graphite" {
            return Err(invalid("datasource type does not match Graphite"));
        }
        let body = json!({"from":from.to_string(),"to":to.to_string(),"queries":[{"refId":"A","datasource":{"uid":p.datasource_uid,"type":"graphite"},"target":p.target,"maxDataPoints":p.max_data_points}]});
        let data = validate_query_result(
            client
                .json(Method::POST, &["api", "ds", "query"], &[], Some(&body))
                .await?,
        )?;
        let series = series_from_frames(&data)?;
        if density_only {
            Ok(
                json!({"series":series.iter().map(density).collect::<Vec<_>>(),"resolution":"returned datapoints (may be consolidated)"}),
            )
        } else {
            Ok(json!({"series":series}))
        }
    }
    pub async fn graphite_metrics(&self, p: &GraphiteMetrics) -> Result<Value, HandError> {
        if p.query.len() > 4096 {
            return Err(invalid("metric query too long"));
        }
        let result = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "graphite",
                &["metrics", "find"],
                &[("query", if p.query.is_empty() { "*" } else { &p.query })],
            )
            .await?;
        let rows = result.as_array().ok_or(HandError::InvalidResponse)?;
        let flag = |v: &Value| v.as_bool().unwrap_or_else(|| v.as_u64() == Some(1));
        Ok(json!(rows.iter().map(|r|json!({"id":r["id"],"text":r["text"],"leaf":flag(&r["leaf"]),"expandable":flag(&r["expandable"])})).collect::<Vec<_>>()))
    }
    pub async fn graphite_tags(&self, p: &GraphiteTags) -> Result<Value, HandError> {
        if p.prefix.len() > 256 {
            return Err(invalid("tag prefix too long"));
        }
        let result = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "graphite",
                &["tags"],
                &[("tagPrefix", &p.prefix)],
            )
            .await?;
        let rows = result.as_array().ok_or(HandError::InvalidResponse)?;
        Ok(json!(
            rows.iter()
                .filter_map(|r| r["tag"].as_str())
                .filter(|t| t.starts_with(&p.prefix))
                .collect::<Vec<_>>()
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frames_density() {
        let data = json!({"results":{"A":{"frames":[{"schema":{"fields":[{"type":"time"},{"name":"cpu","type":"number"}]},"data":{"values":[[1000,2000,3000,4000],[1,null,null,2]]}}]}}});
        let series = series_from_frames(&data).unwrap();
        let d = density(&series[0]);
        assert_eq!(d["fillRatio"], 0.5);
        assert_eq!(d["longestGapSec"], 2);
        assert_eq!(d["lastSeen"], 4);
        assert_eq!(graphite_time("-5min", 1_000_000).unwrap(), 700_000);
    }
}
