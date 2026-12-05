//! Additional Prometheus and TraceQL contracts from upstream.
use crate::{
    grafana::{GrafanaApi, invalid},
    queries::PrometheusQuery,
};
use briareus_hand_core::{AccountDirectory, HandError};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Histogram {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub metric: String,
    pub percentile: f64,
    #[serde(default)]
    pub labels: String,
    #[serde(default = "rate")]
    pub rate_interval: String,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    pub step_seconds: Option<i64>,
}
fn rate() -> String {
    "5m".into()
}
fn expression(p: &Histogram) -> Result<String, HandError> {
    if !p.percentile.is_finite()
        || !(0.0..=100.0).contains(&p.percentile)
        || p.metric.is_empty()
        || p.metric.len() > 256
        || p.metric.ends_with("_bucket")
        || !p.metric.bytes().enumerate().all(|(i, b)| {
            b == b'_' || b == b':' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
        })
    {
        return Err(invalid("invalid base histogram metric or percentile"));
    }
    let n = p
        .rate_interval
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    let value = p.rate_interval[..n]
        .parse::<u32>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid("invalid rateInterval"))?;
    let unit = match &p.rate_interval[n..] {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err(invalid("invalid rateInterval unit")),
    };
    if value.checked_mul(unit).is_none_or(|v| v > 31 * 86400)
        || p.labels.len() > 4096
        || p.labels.contains(['\n', '\r', '{', '}'])
    {
        return Err(invalid("invalid interval or label selector"));
    }
    let labels = if p.labels.is_empty() {
        String::new()
    } else {
        format!("{{{}}}", p.labels)
    };
    Ok(format!(
        "histogram_quantile({}, sum(rate({}_bucket{}[{}])) by (le))",
        p.percentile / 100.0,
        p.metric,
        labels,
        p.rate_interval
    ))
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TraceDocs {
    pub account_id: String,
    pub topic: String,
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn histogram(&self, p: &Histogram) -> Result<Value, HandError> {
        let expr = expression(p)?;
        let q:PrometheusQuery=serde_json::from_value(json!({"account_id":p.account_id,"datasourceUid":p.datasource_uid,"expr":expr,"queryType":"range","startTime":p.start_time.as_deref().unwrap_or("now-1h"),"endTime":p.end_time.as_deref().unwrap_or("now"),"stepSeconds":p.step_seconds.unwrap_or(60)})).map_err(|_|HandError::Configuration)?;
        let result = self.prometheus_query(&q).await?;
        Ok(json!({"query":expr,"result":result}))
    }
    pub async fn traceql_docs(&self, p: &TraceDocs) -> Result<Value, HandError> {
        self.connection(&p.account_id).await?;
        let docs: Value = serde_json::from_str(include_str!("traceql_docs.json"))
            .map_err(|_| HandError::Configuration)?;
        let text = docs
            .get(&p.topic)
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("topic must be basic, aggregates, structural or metrics"))?;
        Ok(json!(text))
    }
}
