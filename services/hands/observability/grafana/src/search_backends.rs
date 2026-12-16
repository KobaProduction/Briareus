//! Bounded native query adaptations. No arbitrary InfluxQL/Flux mutations or
//! raw Elasticsearch DSL are forwarded.
use crate::{
    cloud::{query, range},
    cloud_extra::rows,
    grafana::{GrafanaApi, invalid, uid},
};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp};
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
const INFLUX_WRITE_KEYWORDS: &[&str] = &[
    "INTO", "DROP", "DELETE", "CREATE", "ALTER", "GRANT", "REVOKE", "KILL", "INSERT", "UPDATE",
    "SET",
];

fn influx_query_shape_valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 8192
        && !s.contains([';', '\\', '`'])
        && !s.contains("--")
        && !s.contains("/*")
        && !s.contains("//")
}

fn influx_read(s: &str) -> bool {
    // Reject comments, multi-statements, escapes and backticks before scanning.
    // Conservative: keywords in quoted values can also cause rejection.
    if !influx_query_shape_valid(s) {
        return false;
    }
    let words: Vec<_> = s
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    matches!(words.first().map(String::as_str), Some("SELECT" | "SHOW"))
        && !words
            .iter()
            .any(|w| INFLUX_WRITE_KEYWORDS.contains(&w.as_str()))
}

fn validate_influx_input(input: &InfluxQuery) -> Result<u32, HandError> {
    uid(&input.datasource_uid)?;
    if !influx_read(&input.query) {
        return Err(invalid(
            "only single read-only SELECT or SHOW InfluxQL queries are supported",
        ));
    }
    let limit = input.max_data_points.unwrap_or(1000);
    if !(1..=1000).contains(&limit) {
        return Err(invalid("maxDataPoints must be 1..1000"));
    }
    Ok(limit)
}

fn validate_influx_metadata(metadata: &Value, input: &InfluxQuery) -> Result<(), HandError> {
    if metadata["type"] != "influxdb" {
        return Err(invalid("datasource type does not match tool"));
    }
    let dialect = input
        .dialect
        .as_deref()
        .or_else(|| metadata["jsonData"]["version"].as_str())
        .unwrap_or("influxql");
    if !dialect.eq_ignore_ascii_case("influxql") {
        return Err(invalid(
            "Flux and SQL require a separate read-only query guard",
        ));
    }
    Ok(())
}

async fn search_backend_metadata(client: &JsonHttp, uid: &str) -> Result<Value, HandError> {
    client
        .json(Method::GET, &["api", "datasources", "uid", uid], &[], None)
        .await
}

fn validate_elasticsearch_input(input: &ElasticsearchQuery) -> Result<u32, HandError> {
    uid(&input.datasource_uid)?;
    let limit = input.limit.unwrap_or(10);
    if !(1..=100).contains(&limit)
        || input.index.is_empty()
        || input.index.len() > 256
        || input.query.len() > 16384
        || input.query.trim_start().starts_with('{')
        || input.fields.len() > 50
    {
        return Err(invalid(
            "bounded Lucene query and index required; DSL not supported",
        ));
    }
    Ok(limit)
}

struct ElasticsearchConfig {
    kind: String,
    time_field: String,
    log_message_field: String,
    log_level_field: Option<String>,
}

fn validate_elasticsearch_metadata<'a>(
    metadata: &'a Value,
    input: &ElasticsearchQuery,
) -> Result<&'a str, HandError> {
    let kind = metadata["type"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    if !matches!(kind, "elasticsearch" | "grafana-opensearch-datasource") {
        return Err(invalid("datasource type does not match tool"));
    }
    let configured = metadata["jsonData"]["index"]
        .as_str()
        .or_else(|| metadata["database"].as_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("configured index unavailable"))?;
    if configured != input.index {
        return Err(invalid("index must equal configured datasource index"));
    }
    Ok(kind)
}

fn elasticsearch_config(
    metadata: &Value,
    input: &ElasticsearchQuery,
) -> Result<ElasticsearchConfig, HandError> {
    let kind = validate_elasticsearch_metadata(metadata, input)?;
    let settings = &metadata["jsonData"];
    Ok(ElasticsearchConfig {
        kind: kind.to_owned(),
        time_field: settings["timeField"]
            .as_str()
            .unwrap_or("@timestamp")
            .to_owned(),
        log_message_field: settings["logMessageField"]
            .as_str()
            .unwrap_or("message")
            .to_owned(),
        log_level_field: settings["logLevelField"].as_str().map(str::to_owned),
    })
}

fn elasticsearch_model(
    input: &ElasticsearchQuery,
    config: &ElasticsearchConfig,
    limit: u32,
) -> Value {
    let mut model = json!({
        "index":input.index,
        "query":if input.query.is_empty() { "*" } else { input.query.as_str() },
        "metrics":[{"id":"1","type":"raw_document","settings":{"size":limit.to_string()}}],
        "bucketAggs":[]
    });
    if config.kind == "grafana-opensearch-datasource" {
        model["queryType"] = json!("lucene");
        model["luceneQueryType"] = json!("RawDocument");
        model["timeField"] = json!(config.time_field);
    }
    model
}

fn elasticsearch_fields(
    input: &ElasticsearchQuery,
    config: &ElasticsearchConfig,
) -> Result<Vec<String>, HandError> {
    let mut fields = input.fields.clone();
    match input.format.as_deref().unwrap_or("full") {
        "compact" => {
            fields.push(config.time_field.clone());
            fields.push(config.log_message_field.clone());
            if let Some(level) = &config.log_level_field {
                fields.push(level.clone());
            }
        }
        "full" => {}
        _ => return Err(invalid("format must be full or compact")),
    }
    Ok(fields)
}

fn project_elasticsearch_rows(mut output: Value, fields: &[String]) -> Result<Value, HandError> {
    if fields.is_empty() {
        return Ok(output);
    }
    for row in output["rows"]
        .as_array_mut()
        .ok_or(HandError::InvalidResponse)?
    {
        let object = row.as_object_mut().ok_or(HandError::InvalidResponse)?;
        object.retain(|key, _| fields.contains(key));
    }
    Ok(output)
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn influxdb(&self, input: &InfluxQuery) -> Result<Value, HandError> {
        let limit = validate_influx_input(input)?;
        let client = self.client(&input.account_id).await?;
        let metadata = search_backend_metadata(&client, &input.datasource_uid).await?;
        validate_influx_metadata(&metadata, input)?;
        let response = query(
            &client,
            &input.datasource_uid,
            "influxdb",
            range(input.start.as_deref(), input.end.as_deref())?,
            json!({"query":input.query,"rawQuery":true,"queryType":"influxql","maxDataPoints":limit}),
        )
        .await?;
        let mut result = rows(&response, limit)?;
        result["dialect"] = json!("influxql");
        Ok(result)
    }
    pub async fn elasticsearch(&self, input: &ElasticsearchQuery) -> Result<Value, HandError> {
        let limit = validate_elasticsearch_input(input)?;
        let client = self.client(&input.account_id).await?;
        let metadata = search_backend_metadata(&client, &input.datasource_uid).await?;
        let config = elasticsearch_config(&metadata, input)?;
        let fields = elasticsearch_fields(input, &config)?;
        let model = elasticsearch_model(input, &config, limit);
        let response = query(
            &client,
            &input.datasource_uid,
            &config.kind,
            range(input.start_time.as_deref(), input.end_time.as_deref())?,
            model,
        )
        .await?;
        let output = rows(&response, limit)?;
        project_elasticsearch_rows(output, &fields)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn elasticsearch_input() -> ElasticsearchQuery {
        ElasticsearchQuery {
            account_id: "fixture".into(),
            datasource_uid: "logs".into(),
            index: "logs-*".into(),
            query: String::new(),
            start_time: None,
            end_time: None,
            limit: None,
            format: None,
            fields: Vec::new(),
        }
    }

    fn elasticsearch_metadata(kind: &str) -> Value {
        json!({
            "type":kind,
            "jsonData":{
                "index":"logs-*",
                "timeField":"@timestamp",
                "logMessageField":"body",
                "logLevelField":"severity"
            }
        })
    }

    #[test]
    fn elasticsearch_model_preserves_backend_specific_query_contracts() {
        let input = elasticsearch_input();
        let elastic =
            elasticsearch_config(&elasticsearch_metadata("elasticsearch"), &input).unwrap();
        let model = elasticsearch_model(&input, &elastic, 10);
        assert_eq!(model["query"], "*");
        assert!(model.get("queryType").is_none());

        let opensearch = elasticsearch_config(
            &elasticsearch_metadata("grafana-opensearch-datasource"),
            &input,
        )
        .unwrap();
        let model = elasticsearch_model(&input, &opensearch, 10);
        assert_eq!(model["queryType"], "lucene");
        assert_eq!(model["luceneQueryType"], "RawDocument");
        assert_eq!(model["timeField"], "@timestamp");
    }

    #[test]
    fn elasticsearch_index_and_query_bounds_fail_closed() {
        let mut input = elasticsearch_input();
        assert!(validate_elasticsearch_input(&input).is_ok());
        input.query = "  {\"query\":{}}".into();
        assert!(validate_elasticsearch_input(&input).is_err());
        input.query.clear();
        input.index = "different".into();
        assert!(elasticsearch_config(&elasticsearch_metadata("elasticsearch"), &input).is_err());
        input.index = "logs-*".into();
        input.limit = Some(101);
        assert!(validate_elasticsearch_input(&input).is_err());
    }

    #[test]
    fn elasticsearch_compact_projection_uses_configured_log_fields() {
        let mut input = elasticsearch_input();
        input.format = Some("compact".into());
        let config =
            elasticsearch_config(&elasticsearch_metadata("elasticsearch"), &input).unwrap();
        let fields = elasticsearch_fields(&input, &config).unwrap();
        let output = project_elasticsearch_rows(
            json!({"rows":[{"@timestamp":1,"body":"failed","severity":"error","private":"x"}]}),
            &fields,
        )
        .unwrap();
        assert_eq!(output["rows"][0].as_object().unwrap().len(), 3);
        assert!(output["rows"][0].get("private").is_none());
        input.format = Some("unknown".into());
        assert!(elasticsearch_fields(&input, &config).is_err());
    }

    #[test]
    fn guards() {
        assert!(influx_read("SELECT mean(value) FROM cpu"));
        assert!(!influx_read("SELECT * INTO backup FROM cpu"));
        assert!(!influx_read("SELECT * FROM cpu; DROP DATABASE metrics"));
    }
}
