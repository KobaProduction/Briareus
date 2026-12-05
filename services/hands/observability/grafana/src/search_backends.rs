//! Bounded native query adaptations. No arbitrary InfluxQL/Flux mutations or
//! raw Elasticsearch DSL are forwarded.
use crate::{
    cloud::{query, range},
    cloud_extra::rows,
    grafana::{GrafanaApi, invalid, uid},
};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InfluxQuery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    datasource_uid: String,
    query: String,
    dialect: Option<String>,
    start: Option<String>,
    end: Option<String>,
    max_data_points: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ElasticsearchQuery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    datasource_uid: String,
    index: String,
    query: String,
    start_time: Option<String>,
    end_time: Option<String>,
    limit: Option<u32>,
    format: Option<String>,
    #[serde(default)]
    fields: Vec<String>,
}
fn influx_read(s: &str) -> bool {
    // Reject comments, multi-statements, escapes and backticks before scanning.
    // Conservative: keywords in quoted values can also cause rejection.
    if s.is_empty()
        || s.len() > 8192
        || s.contains([';', '\\', '`'])
        || s.contains("--")
        || s.contains("/*")
        || s.contains("//")
    {
        return false;
    }
    let words: Vec<_> = s
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    matches!(words.first().map(String::as_str), Some("SELECT" | "SHOW"))
        && !words.iter().any(|w| {
            matches!(
                w.as_str(),
                "INTO"
                    | "DROP"
                    | "DELETE"
                    | "CREATE"
                    | "ALTER"
                    | "GRANT"
                    | "REVOKE"
                    | "KILL"
                    | "INSERT"
                    | "UPDATE"
                    | "SET"
            )
        })
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn influxdb(&self, p: &InfluxQuery) -> Result<Value, HandError> {
        uid(&p.datasource_uid)?;
        if !influx_read(&p.query) {
            return Err(invalid(
                "only single read-only SELECT or SHOW InfluxQL queries are supported",
            ));
        }
        let n = p.max_data_points.unwrap_or(1000);
        if !(1..=1000).contains(&n) {
            return Err(invalid("maxDataPoints must be 1..1000"));
        }
        let c = self.client(&p.account_id).await?;
        let meta = c
            .json(
                Method::GET,
                &["api", "datasources", "uid", &p.datasource_uid],
                &[],
                None,
            )
            .await?;
        if meta["type"] != "influxdb" {
            return Err(invalid("datasource type does not match tool"));
        }
        let dialect = p
            .dialect
            .as_deref()
            .or_else(|| meta["jsonData"]["version"].as_str())
            .unwrap_or("influxql");
        if !dialect.eq_ignore_ascii_case("influxql") {
            return Err(invalid(
                "Flux and SQL require a separate read-only query guard",
            ));
        }
        let v = query(
            &c,
            &p.datasource_uid,
            "influxdb",
            range(p.start.as_deref(), p.end.as_deref())?,
            json!({"query":p.query,"rawQuery":true,"queryType":"influxql","maxDataPoints":n}),
        )
        .await?;
        let mut result = rows(&v, n)?;
        result["dialect"] = json!("influxql");
        Ok(result)
    }
    pub async fn elasticsearch(&self, p: &ElasticsearchQuery) -> Result<Value, HandError> {
        uid(&p.datasource_uid)?;
        let n = p.limit.unwrap_or(10);
        if !(1..=100).contains(&n)
            || p.index.is_empty()
            || p.index.len() > 256
            || p.query.len() > 16384
            || p.query.trim_start().starts_with('{')
            || p.fields.len() > 50
        {
            return Err(invalid(
                "bounded Lucene query and index required; DSL not supported",
            ));
        }
        let c = self.client(&p.account_id).await?;
        let meta = c
            .json(
                Method::GET,
                &["api", "datasources", "uid", &p.datasource_uid],
                &[],
                None,
            )
            .await?;
        let kind = meta["type"].as_str().ok_or(HandError::InvalidResponse)?;
        if !matches!(kind, "elasticsearch" | "grafana-opensearch-datasource") {
            return Err(invalid("datasource type does not match tool"));
        }
        let configured = meta["jsonData"]["index"]
            .as_str()
            .or_else(|| meta["database"].as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("configured index unavailable"))?;
        if configured != p.index {
            return Err(invalid("index must equal configured datasource index"));
        }
        let time_field = meta["jsonData"]["timeField"]
            .as_str()
            .unwrap_or("@timestamp");
        let mut model = json!({"index":p.index,"query":if p.query.is_empty(){"*"}else{p.query.as_str()},"metrics":[{"id":"1","type":"raw_document","settings":{"size":n.to_string()}}],"bucketAggs":[]});
        if kind == "grafana-opensearch-datasource" {
            model["queryType"] = json!("lucene");
            model["luceneQueryType"] = json!("RawDocument");
            model["timeField"] = json!(time_field);
        }
        let v = query(
            &c,
            &p.datasource_uid,
            kind,
            range(p.start_time.as_deref(), p.end_time.as_deref())?,
            model,
        )
        .await?;
        let mut out = rows(&v, n)?;
        let mut fields = p.fields.clone();
        match p.format.as_deref().unwrap_or("full") {
            "compact" => {
                fields.push(time_field.to_owned());
                fields.push(
                    meta["jsonData"]["logMessageField"]
                        .as_str()
                        .unwrap_or("message")
                        .to_owned(),
                );
                if let Some(s) = meta["jsonData"]["logLevelField"].as_str() {
                    fields.push(s.to_owned());
                }
            }
            "full" => {}
            _ => return Err(invalid("format must be full or compact")),
        }
        if !fields.is_empty() {
            for row in out["rows"]
                .as_array_mut()
                .ok_or(HandError::InvalidResponse)?
            {
                let obj = row.as_object_mut().ok_or(HandError::InvalidResponse)?;
                obj.retain(|k, _| fields.contains(k));
            }
        }
        Ok(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guards() {
        assert!(influx_read("SELECT mean(value) FROM cpu"));
        assert!(!influx_read("SELECT * INTO backup FROM cpu"));
        assert!(!influx_read("SELECT * FROM cpu; DROP DATABASE metrics"));
    }
}
