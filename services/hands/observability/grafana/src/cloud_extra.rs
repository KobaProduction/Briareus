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
pub(crate) fn rows(v: &Value, limit: u32) -> Result<Value, HandError> {
    let frames = v["results"]["A"]["frames"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let mut columns = Vec::new();
    let mut result = Vec::new();
    let mut total = 0usize;
    for frame in frames {
        let fields = frame["schema"]["fields"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        let vals = frame["data"]["values"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        if fields.len() != vals.len() {
            return Err(HandError::InvalidResponse);
        }
        let names = fields
            .iter()
            .map(|f| f["name"].as_str().ok_or(HandError::InvalidResponse))
            .collect::<Result<Vec<_>, _>>()?;
        for name in &names {
            if !columns.contains(name) {
                columns.push(*name);
            }
        }
        let cols = vals
            .iter()
            .map(|v| v.as_array().ok_or(HandError::InvalidResponse))
            .collect::<Result<Vec<_>, _>>()?;
        let n = cols.first().map_or(0, |v| v.len());
        if cols.iter().any(|v| v.len() != n) {
            return Err(HandError::InvalidResponse);
        }
        total = total.saturating_add(n);
        for i in 0..n.min((limit as usize).saturating_sub(result.len())) {
            let row = names
                .iter()
                .zip(&cols)
                .map(|(name, col)| (name.to_string(), col[i].clone()))
                .collect::<serde_json::Map<_, _>>();
            result.push(Value::Object(row));
        }
    }
    Ok(
        json!({"columns":columns,"rows":result,"rowCount":result.len(),"limit":limit,"truncated":total>limit as usize}),
    )
}
fn azure_metric_model(p: &AzureMetrics) -> Result<Value, HandError> {
    let parts = p.resource_id.split('/').collect::<Vec<_>>();
    if parts.len() < 9
        || parts.len() % 2 == 0
        || !parts[0].is_empty()
        || !parts[1].eq_ignore_ascii_case("subscriptions")
        || !parts[3].eq_ignore_ascii_case("resourceGroups")
        || !parts[5].eq_ignore_ascii_case("providers")
        || parts[1..].iter().any(|v| {
            v.is_empty()
                || v.trim() != *v
                || matches!(*v, "." | "..")
                || v.contains(['\\', '%', '?', '#'])
                || v.chars().any(char::is_control)
        })
    {
        return Err(invalid("invalid ARM resource ID"));
    }
    if !matches!(
        p.aggregation.as_str(),
        "Average" | "Total" | "Minimum" | "Maximum" | "Count"
    ) || p.metric_name.trim().is_empty()
        || p.metric_name.len() > 256
        || p.metric_name.contains(',')
        || !p.time_grain.starts_with('P')
        || p.time_grain.len() > 32
        || !p
            .time_grain
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'P' | b'T' | b'D' | b'H' | b'M' | b'S'))
    {
        return Err(invalid("invalid Azure metric, aggregation or grain"));
    }
    let mut namespace = vec![parts[6]];
    let mut names = Vec::new();
    for pair in parts[7..].chunks_exact(2) {
        if pair[0].eq_ignore_ascii_case("providers") {
            return Err(invalid("extension resource IDs unsupported"));
        }
        namespace.push(pair[0]);
        names.push(pair[1]);
    }
    let ns = namespace.join("/");
    Ok(
        json!({"queryType":"Azure Monitor","subscription":parts[2],"azureMonitor":{"resources":[{"subscription":parts[2],"resourceGroup":parts[4],"resourceName":names.join("/"),"metricNamespace":ns}],"metricNamespace":ns,"metricName":p.metric_name,"aggregation":p.aggregation,"timeGrain":p.time_grain}}),
    )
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
    pub async fn xray_search(&self, p: &XRaySearch) -> Result<Value, HandError> {
        let n = limited(p.limit, 20, 100)?;
        if p.filter_expression.len() > 8192 || p.region.as_ref().is_some_and(|r| r.len() > 128) {
            return Err(invalid("invalid X-Ray filter or region"));
        }
        let mut model = json!({"queryMode":"X-Ray","queryType":"getTraceSummaries","query":p.filter_expression});
        if let Some(region) = &p.region {
            model["region"] = json!(region);
        }
        let c = typed_client(self, &p.account_id, &p.datasource_uid, XRAY).await?;
        rows(
            &query(
                &c,
                &p.datasource_uid,
                XRAY,
                range(p.start.as_deref(), p.end.as_deref())?,
                model,
            )
            .await?,
            n,
        )
    }
    pub async fn xray_get(&self, p: &XRayGet) -> Result<Value, HandError> {
        let id = p.trace_id.trim();
        let valid = if id.len() == 32 {
            id.bytes().all(|b| b.is_ascii_hexdigit())
        } else if let Some(t) = id.strip_prefix("1-") {
            t.split_once('-').is_some_and(|(a, b)| {
                a.len() == 8
                    && b.len() == 24
                    && a.bytes().chain(b.bytes()).all(|b| b.is_ascii_hexdigit())
            })
        } else {
            false
        };
        if !valid || p.region.as_ref().is_some_and(|r| r.len() > 128) {
            return Err(invalid("invalid X-Ray trace ID or region"));
        }
        let mut model = json!({"queryMode":"X-Ray","queryType":"getTrace","query":id});
        if let Some(region) = &p.region {
            model["region"] = json!(region);
        }
        let c = typed_client(self, &p.account_id, &p.datasource_uid, XRAY).await?;
        query(&c, &p.datasource_uid, XRAY, range(None, None)?, model).await
    }
    pub async fn quickwit(&self, p: &QuickwitQuery) -> Result<Value, HandError> {
        uid(&p.datasource_uid)?;
        let n = limited(p.limit, 10, 100)?;
        if p.query.trim().is_empty()
            || p.query.len() > 16384
            || p.query.trim_start().starts_with('{')
        {
            return Err(invalid(
                "only configured-index Lucene queries are supported",
            ));
        }
        let c = self.client(&p.account_id).await?;
        let ds = c
            .json(
                Method::GET,
                &["api", "datasources", "uid", &p.datasource_uid],
                &[],
                None,
            )
            .await?;
        if ds["type"] != QUICKWIT {
            return Err(invalid("datasource type does not match Quickwit"));
        }
        let index = ds["jsonData"]["index"]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| invalid("configured index unavailable"))?;
        if p.index.as_deref().is_some_and(|v| v != index) {
            return Err(invalid("explicit index must match configured index"));
        }
        let result=query(&c,&p.datasource_uid,QUICKWIT,range(p.start_time.as_deref(),p.end_time.as_deref())?,json!({"query":p.query,"metrics":[{"id":"1","type":"raw_document","settings":{"size":n.to_string()}}],"bucketAggs":[]})).await?;
        rows(&result, n)
    }
}
