//! Azure Monitor, X-Ray, Quickwit native query adapters.
use crate::{
    cloud::{query, range, typed_client},
    grafana::{GrafanaApi, invalid, uid},
};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
const AZURE: &str = "grafana-azure-monitor-datasource";
const XRAY: &str = "grafana-x-ray-datasource";
const QUICKWIT: &str = "quickwit-quickwit-datasource";
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AzureLogs {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub query: String,
    pub resources: Vec<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub time_column: Option<String>,
    pub limit: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AzureGraph {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub query: String,
    #[serde(default)]
    pub subscriptions: Vec<String>,
    pub limit: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AzureMetrics {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub resource_id: String,
    pub metric_name: String,
    pub aggregation: String,
    pub time_grain: String,
    pub start: Option<String>,
    pub end: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct XRaySearch {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    #[serde(default)]
    pub filter_expression: String,
    pub start: Option<String>,
    pub end: Option<String>,
    pub region: Option<String>,
    pub limit: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct XRayGet {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub trace_id: String,
    pub region: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuickwitQuery {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_uid: String,
    pub index: Option<String>,
    pub query: String,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    pub limit: Option<u32>,
}
fn limited(n: Option<u32>, d: u32, cap: u32) -> Result<u32, HandError> {
    let n = n.unwrap_or(d);
    if !(1..=cap).contains(&n) {
        return Err(invalid("invalid query result limit"));
    }
    Ok(n)
}
fn kql(s: &str, n: u32) -> Result<String, HandError> {
    let q = s.trim().trim_end_matches(';').trim();
    // Reject management commands and multi-statement queries. Datasource permissions
    // are still authoritative; this is not a full KQL parser.
    if q.is_empty()
        || q.len() > 16384
        || q.contains(';')
        || q.starts_with('.')
        || q.lines().any(|l| l.trim_start().starts_with('.'))
        || q.split('|').skip(1).any(|s| {
            s.split_whitespace()
                .next()
                .is_some_and(|v| v.eq_ignore_ascii_case("render"))
        })
    {
        return Err(invalid("single read query without render required"));
    }
    Ok(format!("{q}\n| take {}", n + 1))
}
struct FrameRows<'a> {
    names: Vec<&'a str>,
    columns: Vec<&'a Vec<Value>>,
    count: usize,
}

fn frame_field_names(fields: &[Value]) -> Result<Vec<&str>, HandError> {
    fields
        .iter()
        .map(|field| field["name"].as_str().ok_or(HandError::InvalidResponse))
        .collect()
}

fn frame_value_columns(values: &[Value]) -> Result<Vec<&Vec<Value>>, HandError> {
    values
        .iter()
        .map(|value| value.as_array().ok_or(HandError::InvalidResponse))
        .collect()
}

fn rectangular_column_count(columns: &[&Vec<Value>]) -> Result<usize, HandError> {
    let count = columns.first().map_or(0, |column| column.len());
    if columns.iter().any(|column| column.len() != count) {
        return Err(HandError::InvalidResponse);
    }
    Ok(count)
}

fn frame_rows(frame: &Value) -> Result<FrameRows<'_>, HandError> {
    let (fields, values) = crate::grafana::frame_fields_and_values(frame)?;
    let names = frame_field_names(fields)?;
    let columns = frame_value_columns(values)?;
    let count = rectangular_column_count(&columns)?;
    Ok(FrameRows {
        names,
        columns,
        count,
    })
}

fn append_frame_rows(
    frame: FrameRows<'_>,
    columns: &mut Vec<String>,
    rows: &mut Vec<Value>,
    total: &mut usize,
    limit: u32,
) {
    for name in &frame.names {
        if !columns.iter().any(|column| column == name) {
            columns.push((*name).to_owned());
        }
    }
    *total = total.saturating_add(frame.count);
    for index in 0..frame.count.min((limit as usize).saturating_sub(rows.len())) {
        let row = frame
            .names
            .iter()
            .zip(&frame.columns)
            .map(|(name, values)| ((*name).to_owned(), values[index].clone()))
            .collect::<serde_json::Map<_, _>>();
        rows.push(Value::Object(row));
    }
}

fn valid_xray_trace_id(value: &str) -> bool {
    if value.len() == 32 {
        return value.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    value
        .strip_prefix("1-")
        .and_then(|tail| tail.split_once('-'))
        .is_some_and(|(version, trace)| {
            version.len() == 8
                && trace.len() == 24
                && version
                    .bytes()
                    .chain(trace.bytes())
                    .all(|byte| byte.is_ascii_hexdigit())
        })
}

fn quickwit_index<'a>(
    datasource: &'a Value,
    requested: Option<&str>,
) -> Result<&'a str, HandError> {
    if datasource["type"] != QUICKWIT {
        return Err(invalid("datasource type does not match Quickwit"));
    }
    let index = datasource["jsonData"]["index"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("configured index unavailable"))?;
    if requested.is_some_and(|requested| requested != index) {
        return Err(invalid("explicit index must match configured index"));
    }
    Ok(index)
}

fn quickwit_query_model(input: &QuickwitQuery, limit: u32) -> Value {
    json!({
        "query":input.query,
        "metrics":[{"id":"1","type":"raw_document","settings":{"size":limit.to_string()}}],
        "bucketAggs":[],
    })
}

pub(crate) fn rows(response: &Value, limit: u32) -> Result<Value, HandError> {
    let frames = response["results"]["A"]["frames"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let mut columns = Vec::new();
    let mut rows = Vec::new();
    let mut total = 0usize;
    for frame in frames {
        let frame = frame_rows(frame)?;
        append_frame_rows(frame, &mut columns, &mut rows, &mut total, limit);
    }
    Ok(json!({
        "columns":columns, "rows":rows, "rowCount":rows.len(),
        "limit":limit, "truncated":total > limit as usize,
    }))
}
struct ArmResourceId {
    subscription: String,
    resource_group: String,
    namespace: String,
    resource_name: String,
}

fn arm_path_shape(parts: &[&str]) -> bool {
    parts.len() >= 9
        && parts.len() % 2 == 1
        && parts[0].is_empty()
        && parts[1].eq_ignore_ascii_case("subscriptions")
        && parts[3].eq_ignore_ascii_case("resourceGroups")
        && parts[5].eq_ignore_ascii_case("providers")
}

fn safe_arm_segments(parts: &[&str]) -> bool {
    parts[1..].iter().all(|part| {
        !part.is_empty()
            && part.trim() == *part
            && !matches!(*part, "." | "..")
            && !part.contains(['\\', '%', '?', '#'])
            && !part.chars().any(char::is_control)
    })
}

fn validate_arm_segments(parts: &[&str]) -> Result<(), HandError> {
    if !arm_path_shape(parts) || !safe_arm_segments(parts) {
        return Err(invalid("invalid ARM resource ID"));
    }
    Ok(())
}

fn arm_hierarchy(parts: &[&str]) -> Result<(String, String), HandError> {
    let mut namespace = vec![parts[6]];
    let mut names = Vec::new();
    for pair in parts[7..].chunks_exact(2) {
        if pair[0].eq_ignore_ascii_case("providers") {
            return Err(invalid("extension resource IDs unsupported"));
        }
        namespace.push(pair[0]);
        names.push(pair[1]);
    }
    Ok((namespace.join("/"), names.join("/")))
}

fn parse_arm_resource_id(input: &str) -> Result<ArmResourceId, HandError> {
    let parts = input.split('/').collect::<Vec<_>>();
    validate_arm_segments(&parts)?;
    let (namespace, resource_name) = arm_hierarchy(&parts)?;
    Ok(ArmResourceId {
        subscription: parts[2].into(),
        resource_group: parts[4].into(),
        namespace,
        resource_name,
    })
}

fn validate_azure_metric(input: &AzureMetrics) -> Result<(), HandError> {
    let aggregation = matches!(
        input.aggregation.as_str(),
        "Average" | "Total" | "Minimum" | "Maximum" | "Count"
    );
    let metric_name = !input.metric_name.trim().is_empty()
        && input.metric_name.len() <= 256
        && !input.metric_name.contains(',');
    let grain = input.time_grain.starts_with('P')
        && input.time_grain.len() <= 32
        && input.time_grain.bytes().all(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'P' | b'T' | b'D' | b'H' | b'M' | b'S')
        });
    if !aggregation || !metric_name || !grain {
        return Err(invalid("invalid Azure metric, aggregation or grain"));
    }
    Ok(())
}

fn azure_metric_model(input: &AzureMetrics) -> Result<Value, HandError> {
    let resource = parse_arm_resource_id(&input.resource_id)?;
    validate_azure_metric(input)?;
    Ok(json!({
        "queryType":"Azure Monitor",
        "subscription":resource.subscription,
        "azureMonitor":{
            "resources":[{
                "subscription":resource.subscription,
                "resourceGroup":resource.resource_group,
                "resourceName":resource.resource_name,
                "metricNamespace":resource.namespace
            }],
            "metricNamespace":resource.namespace,
            "metricName":input.metric_name,
            "aggregation":input.aggregation,
            "timeGrain":input.time_grain
        }
    }))
}
fn xray_search_model(input: &XRaySearch) -> Result<Value, HandError> {
    if input.filter_expression.len() > 8192
        || input
            .region
            .as_ref()
            .is_some_and(|region| region.len() > 128)
    {
        return Err(invalid("invalid X-Ray filter or region"));
    }
    let mut model = json!({
        "queryMode":"X-Ray", "queryType":"getTraceSummaries",
        "query":input.filter_expression,
    });
    if let Some(region) = &input.region {
        model["region"] = json!(region);
    }
    Ok(model)
}

fn xray_get_model(input: &XRayGet) -> Result<Value, HandError> {
    let id = input.trace_id.trim();
    if !valid_xray_trace_id(id)
        || input
            .region
            .as_ref()
            .is_some_and(|region| region.len() > 128)
    {
        return Err(invalid("invalid X-Ray trace ID or region"));
    }
    let mut model = json!({"queryMode":"X-Ray","queryType":"getTrace","query":id});
    if let Some(region) = &input.region {
        model["region"] = json!(region);
    }
    Ok(model)
}

fn quickwit_query_window(input: &QuickwitQuery) -> Result<(u32, (i64, i64)), HandError> {
    uid(&input.datasource_uid)?;
    let limit = limited(input.limit, 10, 100)?;
    if input.query.trim().is_empty()
        || input.query.len() > 16384
        || input.query.trim_start().starts_with('{')
    {
        return Err(invalid(
            "only configured-index Lucene queries are supported",
        ));
    }
    Ok((
        limit,
        range(input.start_time.as_deref(), input.end_time.as_deref())?,
    ))
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn azure_logs(&self, p: &AzureLogs) -> Result<Value, HandError> {
        let n = limited(p.limit, 100, 1000)?;
        if p.resources.is_empty()
            || p.resources.len() > 50
            || p.resources
                .iter()
                .any(|r| !r.starts_with("/subscriptions/") || r.len() > 2048)
        {
            return Err(invalid("Azure resource IDs required"));
        }
        let c = typed_client(self, &p.account_id, &p.datasource_uid, AZURE).await?;
        let v=query(&c,&p.datasource_uid,AZURE,range(p.start.as_deref(),p.end.as_deref())?,json!({"queryType":"Azure Log Analytics","azureLogAnalytics":{"query":kql(&p.query,n)?,"resources":p.resources,"resultFormat":"table","dashboardTime":true,"timeColumn":p.time_column.as_deref().unwrap_or("TimeGenerated")}})).await?;
        rows(&v, n)
    }
    pub async fn azure_graph(&self, p: &AzureGraph) -> Result<Value, HandError> {
        let n = limited(p.limit, 100, 999)?;
        if p.subscriptions.len() > 100 || p.subscriptions.iter().any(|s| s.len() > 128) {
            return Err(invalid("invalid subscriptions"));
        }
        let mut model = json!({"queryType":"Azure Resource Graph","azureResourceGraph":{"query":kql(&p.query,n)?,"resultFormat":"table"}});
        if !p.subscriptions.is_empty() {
            model["subscriptions"] = json!(p.subscriptions);
        }
        let c = typed_client(self, &p.account_id, &p.datasource_uid, AZURE).await?;
        rows(
            &query(&c, &p.datasource_uid, AZURE, range(None, None)?, model).await?,
            n,
        )
    }
    pub async fn azure_metrics(&self, p: &AzureMetrics) -> Result<Value, HandError> {
        let model = azure_metric_model(p)?;
        let c = typed_client(self, &p.account_id, &p.datasource_uid, AZURE).await?;
        query(
            &c,
            &p.datasource_uid,
            AZURE,
            range(p.start.as_deref(), p.end.as_deref())?,
            model,
        )
        .await
    }
    pub async fn xray_search(&self, input: &XRaySearch) -> Result<Value, HandError> {
        let limit = limited(input.limit, 20, 100)?;
        let model = xray_search_model(input)?;
        let client = typed_client(self, &input.account_id, &input.datasource_uid, XRAY).await?;
        let time = range(input.start.as_deref(), input.end.as_deref())?;
        let response = query(&client, &input.datasource_uid, XRAY, time, model).await?;
        rows(&response, limit)
    }
    pub async fn xray_get(&self, input: &XRayGet) -> Result<Value, HandError> {
        let model = xray_get_model(input)?;
        let client = typed_client(self, &input.account_id, &input.datasource_uid, XRAY).await?;
        query(
            &client,
            &input.datasource_uid,
            XRAY,
            range(None, None)?,
            model,
        )
        .await
    }
    pub async fn quickwit(&self, input: &QuickwitQuery) -> Result<Value, HandError> {
        let (limit, time) = quickwit_query_window(input)?;
        let client = self.client(&input.account_id).await?;
        let datasource = client
            .json(
                Method::GET,
                &["api", "datasources", "uid", &input.datasource_uid],
                &[],
                None,
            )
            .await?;
        quickwit_index(&datasource, input.index.as_deref())?;
        let model = quickwit_query_model(input, limit);
        let response = query(&client, &input.datasource_uid, QUICKWIT, time, model).await?;
        rows(&response, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn azure_metrics(resource_id: &str) -> AzureMetrics {
        AzureMetrics {
            account_id: "fixture".into(),
            datasource_uid: "azure".into(),
            resource_id: resource_id.into(),
            metric_name: "CPU".into(),
            aggregation: "Average".into(),
            time_grain: "PT1M".into(),
            start: None,
            end: None,
        }
    }

    #[test]
    fn azure_metric_model_preserves_nested_resource_namespace() {
        let input = azure_metrics(
            "/subscriptions/sub/resourceGroups/rg/providers/Microsoft.Network/virtualNetworks/vnet/subnets/default",
        );
        let model = azure_metric_model(&input).unwrap();
        assert_eq!(
            model["azureMonitor"]["metricNamespace"],
            "Microsoft.Network/virtualNetworks/subnets"
        );
        assert_eq!(
            model["azureMonitor"]["resources"][0]["resourceName"],
            "vnet/default"
        );
    }

    #[test]
    fn azure_metric_model_rejects_traversal_and_extension_resources() {
        let traversal = azure_metrics(
            "/subscriptions/sub/resourceGroups/rg/providers/Microsoft.Compute/virtualMachines/../vm",
        );
        assert!(azure_metric_model(&traversal).is_err());
        let extension = azure_metrics(
            "/subscriptions/sub/resourceGroups/rg/providers/Microsoft.Compute/virtualMachines/vm/providers/Microsoft.Authorization/roleAssignments/id",
        );
        assert!(azure_metric_model(&extension).is_err());
    }

    #[test]
    fn azure_metric_model_rejects_unsupported_aggregation_and_grain() {
        let mut input = azure_metrics(
            "/subscriptions/sub/resourceGroups/rg/providers/Microsoft.Compute/virtualMachines/vm",
        );
        input.aggregation = "Sum".into();
        assert!(azure_metric_model(&input).is_err());
        input.aggregation = "Average".into();
        input.time_grain = "P1W".into();
        assert!(azure_metric_model(&input).is_err());
    }
}
