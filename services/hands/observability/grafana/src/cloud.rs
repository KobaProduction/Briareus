//! CloudWatch and Cloud Logging adapters, based on the pinned upstream tool contracts.
use crate::{
    grafana::{GrafanaApi, invalid, uid, validate_query_result},
    queries::parse_time,
};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) fn range(start: Option<&str>, end: Option<&str>) -> Result<(i64, i64), HandError> {
    let now = chrono::Utc::now().timestamp_millis();
    let parse = |s: &str| s.parse::<i64>().ok().map_or_else(|| parse_time(s, now), Ok);
    let b = parse(end.unwrap_or("now"))?;
    let a = match start {
        Some(v) => parse(v)?,
        None => b
            .checked_sub(3_600_000)
            .ok_or_else(|| invalid("invalid time"))?,
    };
    if a <= 0
        || b.checked_sub(a)
            .is_none_or(|v| !(1..=31 * 86400 * 1000).contains(&v))
    {
        return Err(invalid("time range must be positive and <=31 days"));
    }
    Ok((a, b))
}
pub(crate) async fn typed_client<D: AccountDirectory>(
    api: &GrafanaApi<D>,
    account: &str,
    ds: &str,
    kind: &str,
) -> Result<std::sync::Arc<JsonHttp>, HandError> {
    uid(ds)?;
    let c = api.client(account).await?;
    let meta = c
        .json(Method::GET, &["api", "datasources", "uid", ds], &[], None)
        .await?;
    if meta["type"] != kind {
        return Err(invalid("datasource type does not match tool"));
    }
    Ok(c)
}
pub(crate) async fn query(
    c: &JsonHttp,
    ds: &str,
    kind: &str,
    time: (i64, i64),
    mut model: Value,
) -> Result<Value, HandError> {
    model["refId"] = json!("A");
    model["datasource"] = json!({"uid":ds,"type":kind});
    let body = json!({"from":time.0.to_string(),"to":time.1.to_string(),"queries":[model]});
    validate_query_result(
        c.json(Method::POST, &["api", "ds", "query"], &[], Some(&body))
            .await?,
    )
}
fn text(s: &str) -> Result<(), HandError> {
    if s.trim().is_empty() || s.len() > 4096 {
        return Err(invalid("required parameter missing or too long"));
    }
    Ok(())
}
fn optional(s: &str) -> Result<(), HandError> {
    if s.len() > 4096 {
        return Err(invalid("parameter too long"));
    }
    Ok(())
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudWatchDiscovery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub region: String,
    #[serde(default, rename = "accountId")]
    pub account_id_filter: String,
    #[serde(default)]
    pub namespace: String,
    #[serde(default)]
    pub metric_name: String,
    #[serde(default)]
    pub dimension_key: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub log_group_name: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudWatchQuery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub region: String,
    pub namespace: String,
    pub metric_name: String,
    #[serde(default)]
    pub dimensions: BTreeMap<String, String>,
    #[serde(default = "average")]
    pub statistic: String,
    #[serde(default = "period")]
    pub period: u32,
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(default, rename = "accountId")]
    pub account_filter: String,
}
fn average() -> String {
    "Average".into()
}
fn period() -> u32 {
    300
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudLoggingDiscovery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub bucket_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudLoggingQuery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub project_id: String,
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub bucket_id: String,
    #[serde(default)]
    pub view_id: String,
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(default = "hundred")]
    pub limit: u32,
}
fn hundred() -> u32 {
    100
}
fn append_cloudwatch_metric_filters<'a>(
    input: &'a CloudWatchDiscovery,
    route: &str,
    query: &mut Vec<(&'static str, &'a str)>,
) -> Result<(), HandError> {
    text(&input.namespace)?;
    query.push(("namespace", &input.namespace));
    if route != "metrics" {
        text(&input.metric_name)?;
        query.push(("metricName", &input.metric_name));
    }
    if route == "dimension-values" {
        text(&input.dimension_key)?;
        query.push(("dimensionKey", &input.dimension_key));
    }
    Ok(())
}

fn append_cloudwatch_log_filters<'a>(
    input: &'a CloudWatchDiscovery,
    route: &str,
    query: &mut Vec<(&'static str, &'a str)>,
) -> Result<(), HandError> {
    if route == "log-groups" {
        optional(&input.prefix)?;
        query.push(("logGroupNamePrefix", &input.prefix));
    } else {
        text(&input.log_group_name)?;
        query.push(("logGroupName", &input.log_group_name));
    }
    Ok(())
}

fn append_cloudwatch_discovery_filters<'a>(
    input: &'a CloudWatchDiscovery,
    route: &str,
    query: &mut Vec<(&'static str, &'a str)>,
) -> Result<(), HandError> {
    match route {
        "namespaces" => Ok(()),
        "metrics" | "dimension-keys" | "dimension-values" => {
            append_cloudwatch_metric_filters(input, route, query)
        }
        "log-groups" | "log-group-fields" => append_cloudwatch_log_filters(input, route, query),
        _ => Err(HandError::Configuration),
    }
}

fn cloudwatch_discovery_query<'a>(
    input: &'a CloudWatchDiscovery,
    route: &str,
) -> Result<Vec<(&'static str, &'a str)>, HandError> {
    text(&input.region)?;
    let mut query = vec![("region", input.region.as_str())];
    if !input.account_id_filter.is_empty() {
        optional(&input.account_id_filter)?;
        query.push(("accountId", &input.account_id_filter));
    }
    append_cloudwatch_discovery_filters(input, route, &mut query)?;
    Ok(query)
}

fn cloudwatch_discovery_values(
    response: &Value,
    route: &str,
    account_filter: &str,
) -> Result<Vec<String>, HandError> {
    let rows = response.as_array().ok_or(HandError::InvalidResponse)?;
    rows.iter()
        .map(|row| {
            let value = &row["value"];
            let selected = if route == "log-groups" && !account_filter.is_empty() {
                value["arn"].as_str()
            } else if matches!(route, "metrics" | "log-groups" | "log-group-fields") {
                value["name"].as_str()
            } else {
                value.as_str()
            };
            selected
                .map(str::to_owned)
                .ok_or(HandError::InvalidResponse)
        })
        .collect()
}

fn valid_cloudwatch_dimensions(dimensions: &BTreeMap<String, String>) -> bool {
    dimensions.len() <= 30
        && dimensions
            .iter()
            .all(|(key, value)| key.len() <= 255 && value.len() <= 1024)
}

fn validate_cloudwatch_query_input(input: &CloudWatchQuery) -> Result<(), HandError> {
    for value in [
        &input.region,
        &input.namespace,
        &input.metric_name,
        &input.statistic,
    ] {
        text(value)?;
    }
    optional(&input.account_filter)?;
    if input.period == 0 || input.period > 86400 || !valid_cloudwatch_dimensions(&input.dimensions)
    {
        return Err(invalid("invalid CloudWatch period or dimensions"));
    }
    Ok(())
}

fn cloudwatch_query_time(input: &CloudWatchQuery) -> Result<(i64, i64), HandError> {
    validate_cloudwatch_query_input(input)?;
    let time = range(input.start.as_deref(), input.end.as_deref())?;
    if (time.1 - time.0) / 1000 / i64::from(input.period) > 10000 {
        return Err(invalid("CloudWatch point budget exceeded"));
    }
    Ok(time)
}

fn cloudwatch_model(input: &CloudWatchQuery) -> Result<(i64, i64, Value), HandError> {
    let (start, end) = cloudwatch_query_time(input)?;
    let dimensions = input
        .dimensions
        .iter()
        .map(|(key, value)| (key, vec![value]))
        .collect::<BTreeMap<_, _>>();
    let mut model = json!({
        "type":"timeSeriesQuery", "namespace":input.namespace,
        "metricName":input.metric_name, "dimensions":dimensions,
        "statistic":input.statistic, "period":input.period.to_string(),
        "region":input.region, "matchExact":true,
    });
    if !input.account_filter.is_empty() {
        model["accountId"] = json!(input.account_filter);
    }
    Ok((start, end, model))
}

fn cloud_logging_discovery_query<'a>(
    input: &'a CloudLoggingDiscovery,
    route: &str,
) -> Result<Vec<(&'static str, &'a str)>, HandError> {
    match route {
        "projects" => {
            optional(&input.query)?;
            Ok(vec![("query", input.query.as_str())])
        }
        "logbuckets" | "logviews" => {
            text(&input.project_id)?;
            let mut query = vec![("ProjectId", input.project_id.as_str())];
            if route == "logviews" {
                text(&input.bucket_id)?;
                query.push(("BucketId", input.bucket_id.as_str()));
            }
            Ok(query)
        }
        _ => Err(HandError::Configuration),
    }
}

fn cloud_logging_discovery_values(response: &Value) -> Result<Value, HandError> {
    if response.is_null() {
        return Ok(json!([]));
    }
    let rows = response.as_array().ok_or(HandError::InvalidResponse)?;
    let values = rows
        .iter()
        .map(|row| row.as_str().ok_or(HandError::InvalidResponse))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!(
        values
            .into_iter()
            .filter(|value| !value.trim().is_empty())
            .collect::<Vec<_>>()
    ))
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn cloudwatch_discovery(
        &self,
        input: &CloudWatchDiscovery,
        route: &str,
    ) -> Result<Value, HandError> {
        let query = cloudwatch_discovery_query(input, route)?;
        let client =
            typed_client(self, &input.account_id, &input.datasource_uid, "cloudwatch").await?;
        let path = [
            "api",
            "datasources",
            "uid",
            &input.datasource_uid,
            "resources",
            route,
        ];
        let response = client.json(Method::GET, &path, &query, None).await?;
        Ok(json!(cloudwatch_discovery_values(
            &response,
            route,
            &input.account_id_filter
        )?))
    }
    pub async fn cloudwatch_query(&self, input: &CloudWatchQuery) -> Result<Value, HandError> {
        let (start, end, model) = cloudwatch_model(input)?;
        let client =
            typed_client(self, &input.account_id, &input.datasource_uid, "cloudwatch").await?;
        query(
            &client,
            &input.datasource_uid,
            "cloudwatch",
            (start, end),
            model,
        )
        .await
    }
    pub async fn cloud_logging_discovery(
        &self,
        input: &CloudLoggingDiscovery,
        route: &str,
    ) -> Result<Value, HandError> {
        let query = cloud_logging_discovery_query(input, route)?;
        let client = typed_client(
            self,
            &input.account_id,
            &input.datasource_uid,
            "googlecloud-logging-datasource",
        )
        .await?;
        let path = [
            "api",
            "datasources",
            "uid",
            &input.datasource_uid,
            "resources",
            route,
        ];
        let response = client.json(Method::GET, &path, &query, None).await?;
        cloud_logging_discovery_values(&response)
    }
    pub async fn cloud_logging_query(&self, p: &CloudLoggingQuery) -> Result<Value, HandError> {
        text(&p.project_id)?;
        optional(&p.bucket_id)?;
        optional(&p.view_id)?;
        if p.filter.len() > 16384
            || !(1..=1000).contains(&p.limit)
            || (!p.view_id.is_empty() && p.bucket_id.is_empty())
        {
            return Err(invalid("invalid Cloud Logging filter, scope or limit"));
        }
        let c = typed_client(
            self,
            &p.account_id,
            &p.datasource_uid,
            "googlecloud-logging-datasource",
        )
        .await?;
        query(&c,&p.datasource_uid,"googlecloud-logging-datasource",range(p.start.as_deref(),p.end.as_deref())?,json!({"queryText":p.filter,"projectId":p.project_id,"bucketId":p.bucket_id,"viewId":p.view_id,"maxDataPoints":p.limit+1})).await
    }
}
