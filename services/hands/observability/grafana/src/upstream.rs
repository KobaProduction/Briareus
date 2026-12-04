//! Native adaptation of grafana/mcp-grafana v2.5.0 (Apache-2.0).
//! Provider-specific routes and bounded projections; no arbitrary HTTP tool.
//! See UPSTREAM.md for behavioral differences and outstanding parity.
use crate::grafana::{GrafanaApi, invalid, uid, validate_query_result};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize, JsonSchema)]
pub struct Versions {
    pub account_id: String,
    pub uid: String,
    #[serde(default = "hundred")]
    pub limit: u32,
    #[serde(default)]
    pub start: u32,
}
fn hundred() -> u32 {
    100
}
fn twenty() -> u32 {
    20
}
#[derive(Deserialize, JsonSchema)]
pub struct DashboardVersion {
    pub account_id: String,
    pub uid: String,
    pub version: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
pub struct FolderSearch {
    pub account_id: String,
    #[serde(default)]
    pub query: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct PanelQueries {
    pub account_id: String,
    pub uid: String,
    #[serde(default, rename = "panelId")]
    pub panel_id: Option<i64>,
}
#[derive(Deserialize, JsonSchema)]
pub struct AnnotationSearch {
    pub account_id: String,
    pub from: Option<i64>,
    pub to: Option<i64>,
    #[serde(default = "hundred")]
    pub limit: u32,
    #[serde(rename = "dashboardUid")]
    pub dashboard_uid: Option<String>,
    #[serde(rename = "alertUid")]
    pub alert_uid: Option<String>,
    #[serde(rename = "panelId")]
    pub panel_id: Option<i64>,
    #[serde(rename = "userId")]
    pub user_id: Option<i64>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(rename = "matchAny")]
    pub match_any: Option<bool>,
}
#[derive(Deserialize, JsonSchema)]
pub struct AnnotationTags {
    pub account_id: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default = "hundred")]
    pub limit: u32,
}
#[derive(Deserialize, JsonSchema)]
pub struct Snapshots {
    pub account_id: String,
    #[serde(default)]
    pub query: String,
    #[serde(default = "hundred")]
    pub limit: u32,
}
#[derive(Deserialize, JsonSchema)]
pub struct SnapshotKey {
    pub account_id: String,
    pub key: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct DatasourceSelector {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct LabelValues {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    #[serde(rename = "labelName")]
    pub label_name: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct MetricMetadata {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    #[serde(default)]
    pub metric: String,
    #[serde(default = "hundred")]
    pub limit: u32,
}
#[derive(Deserialize, JsonSchema)]
pub struct TempoSearch {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    pub query: String,
    pub start: String,
    pub end: String,
    #[serde(default = "twenty")]
    pub limit: u32,
    #[serde(default)]
    pub spss: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
pub struct TempoAttributes {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub scope: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct TempoValues {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    pub name: String,
    pub start: String,
    pub end: String,
    #[serde(default, rename = "filter-query")]
    pub filter_query: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct TempoTrace {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    pub trace_id: String,
    pub start: Option<String>,
    pub end: Option<String>,
}
fn limit(value: u32) -> Result<(), HandError> {
    if !(1..=500).contains(&value) {
        return Err(invalid("limit must be 1..500"));
    }
    Ok(())
}
fn segment(value: &str) -> Result<(), HandError> {
    if value.is_empty()
        || value.len() > 256
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
        || matches!(value, "." | "..")
    {
        return Err(invalid("invalid resource identifier"));
    }
    Ok(())
}
fn bounds(start: &str, end: &str) -> Result<(i64, i64), HandError> {
    let parse = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value)
            .map(|d| d.timestamp())
            .map_err(|_| invalid("RFC3339 timestamp required"))
    };
    let (a, b) = (parse(start)?, parse(end)?);
    if a <= 0 || b <= a || b - a > 31 * 86400 {
        return Err(invalid(
            "time range must be positive and no longer than 31 days",
        ));
    }
    Ok((a, b))
}
fn fields(value: &Value, names: &[&str]) -> Value {
    Value::Object(
        names
            .iter()
            .filter_map(|k| value.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}
fn panels(
    value: &Value,
    path: &str,
    result: &mut Vec<(String, Value)>,
    depth: usize,
) -> Result<(), HandError> {
    if depth > 16 || result.len() > 4096 {
        return Err(invalid("dashboard panel tree exceeds bounds"));
    }
    if let Some(items) = value.as_array() {
        for (i, p) in items.iter().enumerate() {
            let at = format!("{path}[{i}]");
            result.push((at.clone(), p.clone()));
            panels(&p["panels"], &format!("{at}.panels"), result, depth + 1)?;
        }
    }
    Ok(())
}
fn dashboard_panels(value: &Value) -> Result<Vec<(String, Value)>, HandError> {
    let mut result = Vec::new();
    panels(&value["panels"], "$.panels", &mut result, 0)?;
    Ok(result)
}
impl<D: AccountDirectory> GrafanaApi<D> {
    async fn read_query(
        &self,
        account: &str,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Value, HandError> {
        self.client(account)
            .await?
            .json(Method::GET, path, query, None)
            .await
    }
    pub async fn dashboard_version(&self, p: &DashboardVersion) -> Result<Value, HandError> {
        uid(&p.uid)?;
        let Some(version) = p.version else {
            let mut value = self.dashboard(&p.account_id, &p.uid).await?;
            value["isV2"] = json!(value["dashboard"].get("elements").is_some());
            return Ok(value);
        };
        if version == 0 {
            return Err(invalid("version must be positive"));
        }
        let value = self
            .get(
                &p.account_id,
                &[
                    "api",
                    "dashboards",
                    "uid",
                    &p.uid,
                    "versions",
                    &version.to_string(),
                ],
            )
            .await?;
        let data = value
            .get("data")
            .filter(|v| v.is_object())
            .ok_or(HandError::InvalidResponse)?;
        Ok(
            json!({"dashboard":data,"isV2":data.get("elements").is_some(),"meta":fields(&value,&["version","createdBy","created"])}),
        )
    }
    pub async fn search_folders(&self, p: &FolderSearch) -> Result<Value, HandError> {
        if p.query.len() > 512 {
            return Err(invalid("query too long"));
        }
        let data = self
            .read_query(
                &p.account_id,
                &["api", "search"],
                &[
                    ("type", "dash-folder"),
                    ("query", &p.query),
                    ("limit", "100"),
                ],
            )
            .await?;
        let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
        Ok(
            json!({"dashboards":rows.iter().map(|r|fields(r,&["uid","title","url","type","folderUid","folderTitle","tags"])).collect::<Vec<_>>(),"total":rows.len()}),
        )
    }
    pub async fn versions(&self, p: &Versions) -> Result<Value, HandError> {
        uid(&p.uid)?;
        limit(p.limit)?;
        let data = self
            .read_query(
                &p.account_id,
                &["api", "dashboards", "uid", &p.uid, "versions"],
                &[
                    ("limit", &p.limit.to_string()),
                    ("start", &p.start.to_string()),
                ],
            )
            .await?;
        let rows = data
            .as_array()
            .or_else(|| data["versions"].as_array())
            .ok_or(HandError::InvalidResponse)?;
        Ok(json!(
            rows.iter()
                .map(|v| fields(v, &["version", "createdBy", "created", "message"]))
                .collect::<Vec<_>>()
        ))
    }
    pub async fn dashboard_summary(&self, account: &str, id: &str) -> Result<Value, HandError> {
        let data = self.dashboard(account, id).await?;
        let dashboard = &data["dashboard"];
        if !dashboard.is_object() {
            return Err(HandError::InvalidResponse);
        }
        if data["isV2"] == true {
            return crate::dashboard_native::summary(&data, id);
        }
        let list = dashboard_panels(dashboard)?;
        let summaries = list
            .iter()
            .map(|(path, p)| {
                let mut value = fields(p, &["id", "title", "type", "description"]);
                value["path"] = json!(path);
                value["queryCount"] = json!(p["targets"].as_array().map_or(0, Vec::len));
                value
            })
            .collect::<Vec<_>>();
        let mut result = fields(
            dashboard,
            &["uid", "title", "description", "tags", "refresh"],
        );
        result["panelCount"] = json!(summaries.len());
        result["panels"] = json!(summaries);
        result["timeRange"] = dashboard["time"].clone();
        result["variables"] = json!(
            dashboard["templating"]["list"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| fields(v, &["name", "type", "label"]))
                .collect::<Vec<_>>()
        );
        Ok(result)
    }
    pub async fn panel_queries(&self, p: &PanelQueries) -> Result<Value, HandError> {
        let data = self.dashboard(&p.account_id, &p.uid).await?;
        if data["isV2"] == true {
            return crate::dashboard_native::panel_queries(&data, p.panel_id);
        }
        let list = dashboard_panels(&data["dashboard"])?;
        let mut queries = Vec::new();
        for (_, panel) in list {
            if p.panel_id
                .is_some_and(|id| panel["id"].as_i64() != Some(id))
            {
                continue;
            }
            for target in panel["targets"].as_array().into_iter().flatten() {
                let query = target["expr"]
                    .as_str()
                    .or_else(|| target["query"].as_str())
                    .or_else(|| target["rawSql"].as_str())
                    .unwrap_or("");
                queries.push(json!({"title":panel["title"],"query":query,"datasource":target.get("datasource").unwrap_or(&panel["datasource"]),"refId":target["refId"],"legendFormat":target["legendFormat"],"target":target}));
            }
        }
        Ok(json!(queries))
    }
    pub async fn annotations(&self, p: &AnnotationSearch) -> Result<Value, HandError> {
        limit(p.limit)?;
        if p.tags.len() > 50 || p.tags.iter().any(|t| t.len() > 256) {
            return Err(invalid("too many or oversized tags"));
        }
        if let Some(id) = &p.dashboard_uid {
            uid(id)?;
        }
        if let Some(id) = &p.alert_uid {
            uid(id)?;
        }
        if p.from.zip(p.to).is_some_and(|(a, b)| a > b) {
            return Err(invalid("invalid annotation time range"));
        }
        let mut q = vec![("limit", p.limit.to_string())];
        for (key, value) in [
            ("from", p.from),
            ("to", p.to),
            ("panelId", p.panel_id),
            ("userId", p.user_id),
        ] {
            if let Some(v) = value {
                q.push((key, v.to_string()));
            }
        }
        for (key, value) in [
            ("dashboardUid", &p.dashboard_uid),
            ("alertUid", &p.alert_uid),
            ("type", &p.kind),
        ] {
            if let Some(v) = value {
                q.push((key, v.clone()));
            }
        }
        if let Some(v) = p.match_any {
            q.push(("matchAny", v.to_string()));
        }
        q.extend(p.tags.iter().map(|tag| ("tags", tag.clone())));
        self.read_query(
            &p.account_id,
            &["api", "annotations"],
            &q.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>(),
        )
        .await
    }
    pub async fn annotation_tags(&self, p: &AnnotationTags) -> Result<Value, HandError> {
        limit(p.limit)?;
        self.read_query(
            &p.account_id,
            &["api", "annotations", "tags"],
            &[("tag", &p.tag), ("limit", &p.limit.to_string())],
        )
        .await
    }
    pub async fn snapshots(&self, p: &Snapshots) -> Result<Value, HandError> {
        limit(p.limit)?;
        let data = self
            .read_query(
                &p.account_id,
                &["api", "dashboard", "snapshots"],
                &[("query", &p.query), ("limit", &p.limit.to_string())],
            )
            .await?;
        let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
        Ok(json!(
            rows.iter()
                .map(|v| fields(
                    v,
                    &[
                        "id",
                        "name",
                        "key",
                        "orgId",
                        "userId",
                        "external",
                        "externalUrl",
                        "expires",
                        "created",
                        "updated"
                    ]
                ))
                .collect::<Vec<_>>()
        ))
    }
    pub async fn snapshot(&self, p: &SnapshotKey) -> Result<Value, HandError> {
        segment(&p.key)?;
        self.get(&p.account_id, &["api", "snapshots", &p.key]).await
    }
    // Upstream resources-first transport and safe read-only fallback.
    pub(crate) async fn datasource_read(
        &self,
        account: &str,
        id: &str,
        kind: &str,
        route: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Value, HandError> {
        uid(id)?;
        let client = self.client(account).await?;
        let source = client
            .json(Method::GET, &["api", "datasources", "uid", id], &[], None)
            .await?;
        if source["type"].as_str() != Some(kind) {
            return Err(invalid("datasource type does not match tool"));
        }
        let mut resources = vec!["api", "datasources", "uid", id, "resources"];
        let mut proxy = vec!["api", "datasources", "proxy", "uid", id];
        proxy.extend_from_slice(route);
        // Loki resources prepend /loki/api/v1; Tempo uses the proxy directly.
        if kind == "loki" {
            resources.extend_from_slice(
                route
                    .get(3..)
                    .ok_or_else(|| invalid("invalid Loki route"))?,
            );
        } else {
            resources.extend_from_slice(route);
        }
        let (primary, fallback) = if kind == "prometheus" {
            (&resources, Some(&proxy))
        } else if matches!(kind, "loki" | "graphite") {
            (&proxy, Some(&resources))
        } else {
            (&proxy, None)
        };
        match client.json(Method::GET, primary, query, None).await {
            Err(HandError::UpstreamStatus(404 | 405)) if fallback.is_some() => {
                client
                    .json(Method::GET, fallback.unwrap(), query, None)
                    .await
            }
            result => result,
        }
    }

    pub async fn prometheus_labels(&self, p: &DatasourceSelector) -> Result<Value, HandError> {
        let data = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "prometheus",
                &["api", "v1", "labels"],
                &[],
            )
            .await?;
        label_data(data)
    }
    pub async fn prometheus_label_values(&self, p: &LabelValues) -> Result<Value, HandError> {
        segment(&p.label_name)?;
        let data = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "prometheus",
                &["api", "v1", "label", &p.label_name, "values"],
                &[],
            )
            .await?;
        label_data(data)
    }
    pub async fn prometheus_metric_names(
        &self,
        p: &DatasourceSelector,
    ) -> Result<Value, HandError> {
        let data = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "prometheus",
                &["api", "v1", "label", "__name__", "values"],
                &[],
            )
            .await?;
        label_data(data)
    }
    pub async fn prometheus_metadata(&self, p: &MetricMetadata) -> Result<Value, HandError> {
        limit(p.limit)?;
        let data = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "prometheus",
                &["api", "v1", "metadata"],
                &[("metric", &p.metric), ("limit", &p.limit.to_string())],
            )
            .await?;
        label_data(data)
    }
    pub async fn loki_labels(&self, p: &DatasourceSelector) -> Result<Value, HandError> {
        let end = chrono::Utc::now()
            .timestamp_nanos_opt()
            .ok_or(HandError::Configuration)?;
        let start = end - 3_600_000_000_000;
        let data = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "loki",
                &["loki", "api", "v1", "labels"],
                &[("start", &start.to_string()), ("end", &end.to_string())],
            )
            .await?;
        label_data(data)
    }
    pub async fn loki_label_values(&self, p: &LabelValues) -> Result<Value, HandError> {
        segment(&p.label_name)?;
        let end = chrono::Utc::now()
            .timestamp_nanos_opt()
            .ok_or(HandError::Configuration)?;
        let start = end - 3_600_000_000_000;
        let data = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                "loki",
                &["loki", "api", "v1", "label", &p.label_name, "values"],
                &[("start", &start.to_string()), ("end", &end.to_string())],
            )
            .await?;
        label_data(data)
    }
    pub async fn tempo_search(&self, p: &TempoSearch) -> Result<Value, HandError> {
        limit(p.limit)?;
        if p.query.trim().is_empty() || p.query.len() > 16384 || p.spss.is_some_and(|n| n > 100) {
            return Err(invalid("invalid TraceQL query or span limit"));
        }
        let (start, end) = bounds(&p.start, &p.end)?;
        let mut q = vec![
            ("q", p.query.clone()),
            ("start", start.to_string()),
            ("end", end.to_string()),
            ("limit", p.limit.to_string()),
        ];
        if let Some(spss) = p.spss {
            q.push(("spss", spss.to_string()));
        }
        self.datasource_read(
            &p.account_id,
            &p.datasource_uid,
            "tempo",
            &["api", "search"],
            &q.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>(),
        )
        .await
    }
    pub async fn tempo_attributes(&self, p: &TempoAttributes) -> Result<Value, HandError> {
        let (a, b) = bounds(&p.start, &p.end)?;
        self.datasource_read(
            &p.account_id,
            &p.datasource_uid,
            "tempo",
            &["api", "v2", "search", "tags"],
            &[
                ("scope", &p.scope),
                ("start", &a.to_string()),
                ("end", &b.to_string()),
            ],
        )
        .await
    }
    pub async fn tempo_values(&self, p: &TempoValues) -> Result<Value, HandError> {
        segment(&p.name)?;
        let (a, b) = bounds(&p.start, &p.end)?;
        self.datasource_read(
            &p.account_id,
            &p.datasource_uid,
            "tempo",
            &["api", "v2", "search", "tag", &p.name, "values"],
            &[
                ("q", &p.filter_query),
                ("start", &a.to_string()),
                ("end", &b.to_string()),
            ],
        )
        .await
    }
    pub async fn tempo_trace(&self, p: &TempoTrace) -> Result<Value, HandError> {
        if p.trace_id.len() != 32 || !p.trace_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("trace ID must be 32 hexadecimal characters"));
        }
        let (from, to) = match (&p.start, &p.end) {
            (None, None) => (0, 0),
            (Some(a), Some(b)) => bounds(a, b)?,
            _ => return Err(invalid("provide both start and end")),
        };
        uid(&p.datasource_uid)?;
        let client = self.client(&p.account_id).await?;
        let data = client
            .json(
                Method::GET,
                &["api", "datasources", "uid", &p.datasource_uid],
                &[],
                None,
            )
            .await?;
        if data["type"].as_str() != Some("tempo") {
            return Err(invalid("datasource is not Tempo"));
        }
        let query = json!({"from":(from*1000).to_string(),"to":(to*1000).to_string(),"queries":[{"refId":"A","datasource":{"uid":p.datasource_uid,"type":"tempo"},"queryType":"traceId","query":p.trace_id}]});
        let result = client
            .json(Method::POST, &["api", "ds", "query"], &[], Some(&query))
            .await?;
        validate_query_result(result)
    }
}
fn label_data(data: Value) -> Result<Value, HandError> {
    if data["status"].as_str() != Some("success") {
        return Err(HandError::InvalidResponse);
    }
    data.get("data").cloned().ok_or(HandError::InvalidResponse)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_and_segments() {
        assert!(bounds("2026-12-01T00:00:00Z", "2026-12-02T00:00:00Z").is_ok());
        assert!(bounds("2026-12-02T00:00:00Z", "2026-12-01T00:00:00Z").is_err());
        assert!(segment("resource.service.name").is_ok());
        assert!(segment("../escape").is_err());
        assert!(segment("..").is_err());
    }
    #[test]
    fn nested_panels_have_paths() {
        let v = json!({"panels":[{"id":1,"panels":[{"id":2}]}]});
        let p = dashboard_panels(&v).unwrap();
        assert_eq!(p[1].0, "$.panels[0].panels[0]");
        assert_eq!(p[1].1["id"], 2);
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct AnnotationCreate {
    pub account_id: String,
    #[serde(rename = "dashboardUid")]
    pub dashboard_uid: Option<String>,
    #[serde(rename = "panelId")]
    pub panel_id: Option<u64>,
    pub time: Option<i64>,
    #[serde(rename = "timeEnd")]
    pub time_end: Option<i64>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub text: String,
    pub data: Option<Value>,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct AnnotationUpdate {
    pub account_id: String,
    pub id: u64,
    pub text: Option<String>,
    pub time: Option<i64>,
    #[serde(rename = "timeEnd")]
    pub time_end: Option<i64>,
    pub tags: Option<Vec<String>>,
    pub data: Option<Value>,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct AnnotationDelete {
    pub account_id: String,
    pub id: u64,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct SnapshotCreate {
    pub account_id: String,
    pub dashboard: Value,
    #[serde(default)]
    pub name: String,
    pub expires: Option<u64>,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct SnapshotDelete {
    pub account_id: String,
    pub key: String,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct TempoMetrics {
    pub account_id: String,
    #[serde(rename = "datasourceUid")]
    pub datasource_uid: String,
    pub query: String,
    #[serde(default = "range")]
    #[serde(rename = "type")]
    pub query_type: String,
    pub start: String,
    pub end: String,
}
fn range() -> String {
    "range".into()
}
fn validate_annotation(
    text: Option<&str>,
    tags: Option<&[String]>,
    from: Option<i64>,
    to: Option<i64>,
    data: Option<&Value>,
) -> Result<(), HandError> {
    if text.is_some_and(|v| v.len() > 16384)
        || tags.is_some_and(|t| t.len() > 50 || t.iter().any(|v| v.len() > 256))
        || from.is_some_and(|v| v < 0)
        || to.is_some_and(|v| v < 0)
        || from.zip(to).is_some_and(|(a, b)| b < a)
    {
        return Err(invalid("invalid annotation fields or time range"));
    }
    if data.is_some_and(|v| !v.is_object() || v.to_string().len() > 65536) {
        return Err(invalid("annotation data must be an object <= 64 KiB"));
    }
    Ok(())
}
fn provided(value: Value) -> Value {
    Value::Object(
        value
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    )
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn create_annotation(&self, p: &AnnotationCreate) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if p.text.trim().is_empty() {
            return Err(invalid("annotation text is required"));
        }
        if let Some(id) = &p.dashboard_uid {
            uid(id)?;
        }
        validate_annotation(
            Some(&p.text),
            Some(&p.tags),
            p.time,
            p.time_end,
            p.data.as_ref(),
        )?;
        let body = provided(
            json!({"dashboardUID":p.dashboard_uid,"panelId":p.panel_id,"time":p.time,"timeEnd":p.time_end,"tags":p.tags,"text":p.text,"data":p.data}),
        );
        self.client(&p.account_id)
            .await?
            .json(Method::POST, &["api", "annotations"], &[], Some(&body))
            .await
    }
    pub async fn update_annotation(&self, p: &AnnotationUpdate) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if p.id == 0 {
            return Err(invalid("annotation ID must be positive"));
        }
        validate_annotation(
            p.text.as_deref(),
            p.tags.as_deref(),
            p.time,
            p.time_end,
            p.data.as_ref(),
        )?;
        let body = provided(
            json!({"text":p.text,"time":p.time,"timeEnd":p.time_end,"tags":p.tags,"data":p.data}),
        );
        if body.as_object().is_none_or(|v| v.is_empty()) {
            return Err(invalid("at least one field must be provided"));
        }
        self.client(&p.account_id)
            .await?
            .json(
                Method::PATCH,
                &["api", "annotations", &p.id.to_string()],
                &[],
                Some(&body),
            )
            .await
    }
    pub async fn delete_annotation(&self, p: &AnnotationDelete) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if p.id == 0 {
            return Err(invalid("annotation ID must be positive"));
        }
        self.client(&p.account_id)
            .await?
            .json(
                Method::DELETE,
                &["api", "annotations", &p.id.to_string()],
                &[],
                None,
            )
            .await
    }
    pub async fn create_snapshot(&self, p: &SnapshotCreate) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if p.dashboard.as_object().is_none_or(|v| v.is_empty())
            || p.dashboard.to_string().len() > 1024 * 1024
            || p.name.len() > 256
            || p.expires.is_some_and(|v| !(1..=31 * 86400).contains(&v))
        {
            return Err(invalid("invalid snapshot model, name, or expiry"));
        }
        // External publication intentionally excluded until scoped policy exists.
        let body = provided(
            json!({"dashboard":p.dashboard,"name":p.name,"expires":p.expires.unwrap_or(3600),"external":false}),
        );
        let result = self
            .client(&p.account_id)
            .await?
            .json(Method::POST, &["api", "snapshots"], &[], Some(&body))
            .await?;
        Ok(fields(&result, &["id", "key", "url"]))
    }
    pub async fn delete_snapshot(&self, p: &SnapshotDelete) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        segment(&p.key)?;
        self.client(&p.account_id)
            .await?
            .json(Method::DELETE, &["api", "snapshots", &p.key], &[], None)
            .await
    }
    pub async fn tempo_metrics(&self, p: &TempoMetrics) -> Result<Value, HandError> {
        if !matches!(p.query_type.as_str(), "range" | "instant")
            || p.query.trim().is_empty()
            || p.query.len() > 16384
        {
            return Err(invalid("invalid TraceQL metrics query or type"));
        }
        let (start, end) = bounds(&p.start, &p.end)?;
        let endpoint = if p.query_type == "instant" {
            "query"
        } else {
            "query_range"
        };
        self.datasource_read(
            &p.account_id,
            &p.datasource_uid,
            "tempo",
            &["api", "metrics", endpoint],
            &[
                ("q", &p.query),
                ("start", &(i128::from(start) * 1_000_000_000).to_string()),
                ("end", &(i128::from(end) * 1_000_000_000).to_string()),
            ],
        )
        .await
    }
}
