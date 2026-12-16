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
fn validate_histogram_metric(input: &Histogram) -> Result<(), HandError> {
    let metric = input.metric.as_str();
    if !input.percentile.is_finite()
        || !(0.0..=100.0).contains(&input.percentile)
        || metric.is_empty()
        || metric.len() > 256
        || metric.ends_with("_bucket")
        || !metric.bytes().enumerate().all(|(index, byte)| {
            byte == b'_'
                || byte == b':'
                || byte.is_ascii_alphabetic()
                || (index > 0 && byte.is_ascii_digit())
        })
    {
        return Err(invalid("invalid base histogram metric or percentile"));
    }
    Ok(())
}

fn rate_interval_seconds(value: &str) -> Result<u32, HandError> {
    let count = value.bytes().take_while(u8::is_ascii_digit).count();
    let amount = value[..count]
        .parse::<u32>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| invalid("invalid rateInterval"))?;
    let unit = match &value[count..] {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err(invalid("invalid rateInterval unit")),
    };
    amount
        .checked_mul(unit)
        .filter(|seconds| *seconds <= 31 * 86400)
        .ok_or_else(|| invalid("invalid interval or label selector"))
}

fn histogram_label_selector(value: &str) -> Result<String, HandError> {
    if value.len() > 4096 || value.contains(['\n', '\r', '{', '}']) {
        return Err(invalid("invalid interval or label selector"));
    }
    Ok(if value.is_empty() {
        String::new()
    } else {
        format!("{{{value}}}")
    })
}

fn expression(input: &Histogram) -> Result<String, HandError> {
    validate_histogram_metric(input)?;
    rate_interval_seconds(&input.rate_interval)?;
    let labels = histogram_label_selector(&input.labels)?;
    Ok(format!(
        "histogram_quantile({}, sum(rate({}_bucket{}[{}])) by (le))",
        input.percentile / 100.0,
        input.metric,
        labels,
        input.rate_interval,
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
