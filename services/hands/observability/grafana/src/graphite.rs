//! Graphite tools adapted from upstream tools/graphite.go.
use crate::upstream::{DatasourceKind, DatasourceRead};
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
const GRAPHITE_MAX_SAMPLES: usize = 50_000;
const GRAPHITE_MAX_SERIES: usize = 500;
const GRAPHITE_MAX_WINDOW_MS: i64 = 31 * 86_400_000;

fn graphite_day(value: &str) -> Result<Option<i64>, HandError> {
    if value.len() != 8 {
        return Ok(None);
    }
    let Ok(day) = chrono::NaiveDate::parse_from_str(value, "%Y%m%d") else {
        return Ok(None);
    };
    Ok(Some(
        day.and_hms_opt(0, 0, 0)
            .ok_or(HandError::InvalidResponse)?
            .and_utc()
            .timestamp_millis(),
    ))
}

fn graphite_epoch(value: &str) -> Result<Option<i64>, HandError> {
    let Ok(seconds) = value.parse::<u64>() else {
        return Ok(None);
    };
    Ok(Some(
        i64::try_from(seconds)
            .ok()
            .and_then(|seconds| seconds.checked_mul(1000))
            .ok_or_else(|| invalid("invalid Unix seconds"))?,
    ))
}

fn graphite_relative(value: &str, now: i64) -> Result<i64, HandError> {
    let count = value.bytes().take_while(u8::is_ascii_digit).count();
    let amount = value[..count]
        .parse::<i64>()
        .map_err(|_| invalid("invalid Graphite relative duration"))?;
    let unit: i64 = match &value[count..] {
        "s" | "sec" | "seconds" => 1000,
        "m" | "min" | "minutes" => 60_000,
        "h" | "hours" => 3_600_000,
        "d" | "days" => 86_400_000,
        "w" | "weeks" => 604_800_000,
        _ => return Err(invalid("unsupported Graphite relative time unit")),
    };
    amount
        .checked_mul(unit)
        .and_then(|ms| now.checked_sub(ms))
        .ok_or_else(|| invalid("invalid Graphite time"))
}

fn graphite_time(value: &str, now: i64) -> Result<i64, HandError> {
    if value.len() > 128 {
        return Err(invalid("invalid Graphite time"));
    }
    if let Some(time) = graphite_day(value)? {
        return Ok(time);
    }
    if let Some(time) = graphite_epoch(value)? {
        return Ok(time);
    }
    if let Some(relative) = value.strip_prefix('-') {
        return graphite_relative(relative, now);
    }
    parse_time(value, now)
}
struct GraphiteFrame<'a> {
    fields: &'a [Value],
    columns: &'a [Value],
    times: &'a [Value],
}

impl<'a> GraphiteFrame<'a> {
    fn parse(frame: &'a Value) -> Result<Option<Self>, HandError> {
        let (fields, columns) = crate::grafana::frame_fields_and_values(frame)?;
        let Some(index) = fields.iter().position(|field| field["type"] == "time") else {
            return Ok(None);
        };
        let times = columns[index]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        Ok(Some(Self {
            fields,
            columns,
            times,
        }))
    }
}

fn graphite_points(times: &[Value], values: &[Value]) -> Result<Vec<Point>, HandError> {
    times
        .iter()
        .zip(values)
        .map(|(time, value)| {
            let stamp = time.as_i64().ok_or(HandError::InvalidResponse)?;
            if !value.is_null() && !value.is_number() {
                return Err(HandError::InvalidResponse);
            }
            Ok(Point {
                timestamp: stamp.div_euclid(1000),
                value: value.as_f64(),
            })
        })
        .collect()
}

fn graphite_series(field: &Value, datapoints: Vec<Point>) -> Result<Series, HandError> {
    let name = field["config"]["displayNameFromDS"]
        .as_str()
        .or_else(|| field["name"].as_str())
        .ok_or(HandError::InvalidResponse)?;
    Ok(Series {
        target: name.to_owned(),
        tags: field.get("labels").cloned().unwrap_or_else(|| json!({})),
        datapoints,
    })
}

#[derive(Default)]
struct SeriesCollection {
    series: Vec<Series>,
    samples: usize,
}

impl SeriesCollection {
    fn push(&mut self, field: &Value, values: &Value, times: &[Value]) -> Result<(), HandError> {
        let values = values.as_array().ok_or(HandError::InvalidResponse)?;
        if values.len() != times.len() {
            return Err(HandError::InvalidResponse);
        }
        self.samples = self.samples.saturating_add(values.len());
        if self.samples > GRAPHITE_MAX_SAMPLES || self.series.len() >= GRAPHITE_MAX_SERIES {
            return Err(invalid("Graphite result exceeds sample budget"));
        }
        let points = graphite_points(times, values)?;
        self.series.push(graphite_series(field, points)?);
        Ok(())
    }

    fn extend(&mut self, frame: &GraphiteFrame<'_>) -> Result<(), HandError> {
        for (index, field) in frame.fields.iter().enumerate() {
            if field["type"] == "number" {
                self.push(field, &frame.columns[index], frame.times)?;
            }
        }
        Ok(())
    }
}

fn series_from_frames(data: &Value) -> Result<Vec<Series>, HandError> {
    let frames = data["results"]["A"]["frames"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let mut series = SeriesCollection::default();
    for frame in frames {
        if let Some(frame) = GraphiteFrame::parse(frame)? {
            series.extend(&frame)?;
        }
    }
    Ok(series.series)
}
fn point_interval(points: &[Point]) -> i64 {
    points
        .get(1)
        .zip(points.first())
        .and_then(|(next, first)| next.timestamp.checked_sub(first.timestamp))
        .unwrap_or(0)
        .max(0)
}

#[derive(Default)]
struct DensityStats {
    non_null: usize,
    longest_gap: i64,
    last_seen: Option<i64>,
}

impl DensityStats {
    fn scan(points: &[Point]) -> Self {
        let mut stats = Self::default();
        let mut gap = 0i64;
        for point in points {
            if point.value.is_some() {
                stats.non_null += 1;
                gap = 0;
                stats.last_seen = Some(point.timestamp);
            } else {
                gap += 1;
                stats.longest_gap = stats.longest_gap.max(gap);
            }
        }
        stats
    }
}

#[derive(Clone, Copy)]
pub(crate) enum GraphiteProjection {
    Series,
    Density,
}

impl GraphiteProjection {
    fn project(self, series: Vec<Series>) -> Value {
        match self {
            Self::Series => json!({"series":series}),
            Self::Density => json!({
                "series":series.iter().map(density).collect::<Vec<_>>(),
                "resolution":"returned datapoints (may be consolidated)",
            }),
        }
    }
}

impl GraphiteQuery {
    fn window(&self, now: i64) -> Result<(i64, i64), HandError> {
        uid(&self.datasource_uid)?;
        if self.target.trim().is_empty()
            || self.target.len() > 16384
            || !(1..=1000).contains(&self.max_data_points)
        {
            return Err(invalid("target and 1..1000 maxDataPoints required"));
        }
        let from = graphite_time(self.from.as_deref().unwrap_or("-1h"), now)?;
        let to = graphite_time(self.until.as_deref().unwrap_or("now"), now)?;
        if from <= 0
            || to
                .checked_sub(from)
                .is_none_or(|delta| !(1..=GRAPHITE_MAX_WINDOW_MS).contains(&delta))
        {
            return Err(invalid("invalid or oversized time range"));
        }
        Ok((from, to))
    }

    fn payload(&self, from: i64, to: i64) -> Value {
        json!({
            "from":from.to_string(), "to":to.to_string(),
            "queries":[{
                "refId":"A", "datasource":{"uid":self.datasource_uid,"type":"graphite"},
                "target":self.target, "maxDataPoints":self.max_data_points,
            }],
        })
    }
}

fn graphite_tree(result: &Value) -> Result<Value, HandError> {
    let rows = result.as_array().ok_or(HandError::InvalidResponse)?;
    let flag = |value: &Value| value.as_bool().unwrap_or_else(|| value.as_u64() == Some(1));
    Ok(json!(
        rows.iter()
            .map(|row| json!({
                "id":row["id"], "text":row["text"],
                "leaf":flag(&row["leaf"]), "expandable":flag(&row["expandable"]),
            }))
            .collect::<Vec<_>>()
    ))
}

fn density(series: &Series) -> Value {
    let points = &series.datapoints;
    let stats = DensityStats::scan(points);
    let step = point_interval(points);
    json!({
        "target": series.target,
        "fillRatio": if points.is_empty() {0.0} else {stats.non_null as f64/points.len() as f64},
        "totalPoints": points.len(),
        "nonNullPoints": stats.non_null,
        "lastSeen": stats.last_seen,
        "longestGapSec": stats.longest_gap.saturating_mul(step),
        "estimatedInterval": step,
    })
}
fn graphite_tag_names(result: &Value, prefix: &str) -> Result<Value, HandError> {
    let rows = result.as_array().ok_or(HandError::InvalidResponse)?;
    Ok(json!(
        rows.iter()
            .filter_map(|row| row["tag"].as_str())
            .filter(|tag| tag.starts_with(prefix))
            .collect::<Vec<_>>()
    ))
}

impl<D: AccountDirectory> GrafanaApi<D> {
    async fn graphite_client(
        &self,
        account: &str,
        id: &str,
    ) -> Result<std::sync::Arc<briareus_hand_core::JsonHttp>, HandError> {
        let client = self.client(account).await?;
        let source = client
            .json(Method::GET, &["api", "datasources", "uid", id], &[], None)
            .await?;
        if source["type"] != "graphite" {
            return Err(invalid("datasource type does not match Graphite"));
        }
        Ok(client)
    }

    pub async fn graphite_query(
        &self,
        input: &GraphiteQuery,
        mode: GraphiteProjection,
    ) -> Result<Value, HandError> {
        let (from, to) = input.window(chrono::Utc::now().timestamp_millis())?;
        let client = self
            .graphite_client(&input.account_id, &input.datasource_uid)
            .await?;
        let payload = input.payload(from, to);
        let response = client
            .json(Method::POST, &["api", "ds", "query"], &[], Some(&payload))
            .await?;
        let frames = validate_query_result(response)?;
        Ok(mode.project(series_from_frames(&frames)?))
    }
    pub async fn graphite_metrics(&self, input: &GraphiteMetrics) -> Result<Value, HandError> {
        if input.query.len() > 4096 {
            return Err(invalid("metric query too long"));
        }
        let query = if input.query.is_empty() {
            "*"
        } else {
            &input.query
        };
        let route = ["metrics", "find"];
        let params = [("query", query)];
        let request = DatasourceRead::new(DatasourceKind::Graphite, &route, &params);
        let response = self
            .datasource_read(&input.account_id, &input.datasource_uid, request)
            .await?;
        graphite_tree(&response)
    }
    pub async fn graphite_tags(&self, input: &GraphiteTags) -> Result<Value, HandError> {
        if input.prefix.len() > 256 {
            return Err(invalid("tag prefix too long"));
        }
        let response = self
            .datasource_read(
                &input.account_id,
                &input.datasource_uid,
                DatasourceRead::new(
                    DatasourceKind::Graphite,
                    &["tags"],
                    &[("tagPrefix", &input.prefix)],
                ),
            )
            .await?;
        graphite_tag_names(&response, &input.prefix)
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
