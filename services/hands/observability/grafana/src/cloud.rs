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
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn cloudwatch_discovery(
        &self,
        p: &CloudWatchDiscovery,
        route: &str,
    ) -> Result<Value, HandError> {
        text(&p.region)?;
        let mut q = vec![("region", p.region.as_str())];
        if !p.account_id_filter.is_empty() {
            optional(&p.account_id_filter)?;
            q.push(("accountId", &p.account_id_filter));
        }
        match route {
            "namespaces" => {}
            "metrics" | "dimension-keys" | "dimension-values" => {
                text(&p.namespace)?;
                q.push(("namespace", &p.namespace));
                if route != "metrics" {
                    text(&p.metric_name)?;
                    q.push(("metricName", &p.metric_name));
                }
                if route == "dimension-values" {
                    text(&p.dimension_key)?;
                    q.push(("dimensionKey", &p.dimension_key));
                }
            }
            "log-groups" => {
                optional(&p.prefix)?;
                q.push(("logGroupNamePrefix", &p.prefix));
            }
            "log-group-fields" => {
                text(&p.log_group_name)?;
                q.push(("logGroupName", &p.log_group_name));
            }
            _ => return Err(HandError::Configuration),
        }
        let c = typed_client(self, &p.account_id, &p.datasource_uid, "cloudwatch").await?;
        let data = c
            .json(
                Method::GET,
                &[
                    "api",
                    "datasources",
                    "uid",
                    &p.datasource_uid,
                    "resources",
                    route,
                ],
                &q,
                None,
            )
            .await?;
        let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
        let mut items = Vec::new();
        for row in rows {
            let v = &row["value"];
            let s = if route == "log-groups" && !p.account_id_filter.is_empty() {
                v["arn"].as_str()
            } else if matches!(route, "metrics" | "log-groups" | "log-group-fields") {
                v["name"].as_str()
            } else {
                v.as_str()
            };
            items.push(s.ok_or(HandError::InvalidResponse)?);
        }
        Ok(json!(items))
    }
    pub async fn cloudwatch_query(&self, p: &CloudWatchQuery) -> Result<Value, HandError> {
        for s in [&p.region, &p.namespace, &p.metric_name, &p.statistic] {
            text(s)?;
        }
        optional(&p.account_filter)?;
        if p.period == 0
            || p.period > 86400
            || p.dimensions.len() > 30
            || p.dimensions
                .iter()
                .any(|(k, v)| k.len() > 255 || v.len() > 1024)
        {
            return Err(invalid("invalid CloudWatch period or dimensions"));
        }
        let t = range(p.start.as_deref(), p.end.as_deref())?;
        if (t.1 - t.0) / 1000 / i64::from(p.period) > 10000 {
            return Err(invalid("CloudWatch point budget exceeded"));
        }
        let dims = p
            .dimensions
            .iter()
            .map(|(k, v)| (k, vec![v]))
            .collect::<BTreeMap<_, _>>();
        let mut model = json!({"type":"timeSeriesQuery","namespace":p.namespace,"metricName":p.metric_name,"dimensions":dims,"statistic":p.statistic,"period":p.period.to_string(),"region":p.region,"matchExact":true});
        if !p.account_filter.is_empty() {
            model["accountId"] = json!(p.account_filter);
        }
        let c = typed_client(self, &p.account_id, &p.datasource_uid, "cloudwatch").await?;
        query(&c, &p.datasource_uid, "cloudwatch", t, model).await
    }
    pub async fn cloud_logging_discovery(
        &self,
        p: &CloudLoggingDiscovery,
        route: &str,
    ) -> Result<Value, HandError> {
        let mut q = Vec::new();
        match route {
            "projects" => {
                optional(&p.query)?;
                q.push(("query", p.query.as_str()));
            }
            "logbuckets" | "logviews" => {
                text(&p.project_id)?;
                q.push(("ProjectId", p.project_id.as_str()));
                if route == "logviews" {
                    text(&p.bucket_id)?;
                    q.push(("BucketId", &p.bucket_id));
                }
            }
            _ => return Err(HandError::Configuration),
        }
        let c = typed_client(
            self,
            &p.account_id,
            &p.datasource_uid,
            "googlecloud-logging-datasource",
        )
        .await?;
        let data = c
            .json(
                Method::GET,
                &[
                    "api",
                    "datasources",
                    "uid",
                    &p.datasource_uid,
                    "resources",
                    route,
                ],
                &q,
                None,
            )
            .await?;
        if data.is_null() {
            return Ok(json!([]));
        }
        let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
        let values = rows
            .iter()
            .map(|v| v.as_str().ok_or(HandError::InvalidResponse))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!(
            values
                .into_iter()
                .filter(|v| !v.trim().is_empty())
                .collect::<Vec<_>>()
        ))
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
