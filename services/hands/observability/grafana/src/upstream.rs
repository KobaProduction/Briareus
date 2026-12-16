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
fn current_dashboard_version(mut dashboard: Value) -> Value {
    dashboard["isV2"] = json!(dashboard["dashboard"].get("elements").is_some());
    dashboard
}

fn saved_dashboard_version(response: &Value) -> Result<Value, HandError> {
    let dashboard = response
        .get("data")
        .filter(|value| value.is_object())
        .ok_or(HandError::InvalidResponse)?;
    Ok(json!({
        "dashboard": dashboard,
        "isV2": dashboard.get("elements").is_some(),
        "meta": fields(response, &["version", "createdBy", "created"]),
    }))
}

fn version_history(response: &Value) -> Result<Value, HandError> {
    let versions = response
        .as_array()
        .or_else(|| response["versions"].as_array())
        .ok_or(HandError::InvalidResponse)?;
    Ok(json!(
        versions
            .iter()
            .map(|version| fields(version, &["version", "createdBy", "created", "message"],))
            .collect::<Vec<_>>()
    ))
}

fn classic_panel_summary(path: &str, panel: &Value) -> Value {
    let mut result = fields(panel, &["id", "title", "type", "description"]);
    result["path"] = json!(path);
    result["queryCount"] = json!(panel["targets"].as_array().map_or(0, Vec::len));
    result
}

fn classic_dashboard_variables(dashboard: &Value) -> Vec<Value> {
    dashboard["templating"]["list"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| fields(value, &["name", "type", "label"]))
        .collect()
}

fn classic_dashboard_summary(dashboard: &Value) -> Result<Value, HandError> {
    let panels: Vec<_> = dashboard_panels(dashboard)?
        .iter()
        .map(|(path, panel)| classic_panel_summary(path, panel))
        .collect();
    let mut result = fields(
        dashboard,
        &["uid", "title", "description", "tags", "refresh"],
    );
    result["panelCount"] = json!(panels.len());
    result["panels"] = json!(panels);
    result["timeRange"] = dashboard["time"].clone();
    result["variables"] = json!(classic_dashboard_variables(dashboard));
    Ok(result)
}

fn panel_target(panel: &Value, target: &Value) -> Value {
    let query = target["expr"]
        .as_str()
        .or_else(|| target["query"].as_str())
        .or_else(|| target["rawSql"].as_str())
        .unwrap_or("");
    json!({
        "title": panel["title"], "query": query,
        "datasource": target.get("datasource").unwrap_or(&panel["datasource"]),
        "refId": target["refId"], "legendFormat": target["legendFormat"],
        "target": target,
    })
}

fn classic_panel_queries(dashboard: &Value, panel_id: Option<i64>) -> Result<Value, HandError> {
    let mut queries = Vec::new();
    for (_, panel) in dashboard_panels(dashboard)? {
        if panel_id.is_some_and(|id| panel["id"].as_i64() != Some(id)) {
            continue;
        }
        for target in panel["targets"].as_array().into_iter().flatten() {
            queries.push(panel_target(&panel, target));
        }
    }
    Ok(json!(queries))
}

impl AnnotationSearch {
    fn validate(&self) -> Result<(), HandError> {
        limit(self.limit)?;
        if self.tags.len() > 50 || self.tags.iter().any(|tag| tag.len() > 256) {
            return Err(invalid("too many or oversized tags"));
        }
        for id in [&self.dashboard_uid, &self.alert_uid].into_iter().flatten() {
            uid(id)?;
        }
        if self
            .from
            .zip(self.to)
            .is_some_and(|(start, end)| start > end)
        {
            return Err(invalid("invalid annotation time range"));
        }
        Ok(())
    }

    fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = vec![("limit", self.limit.to_string())];
        for (key, value) in [
            ("from", self.from),
            ("to", self.to),
            ("panelId", self.panel_id),
            ("userId", self.user_id),
        ] {
            if let Some(value) = value {
                query.push((key, value.to_string()));
            }
        }
        self.append_filters(&mut query);
        query
    }

    fn append_filters(&self, query: &mut Vec<(&'static str, String)>) {
        for (key, value) in [
            ("dashboardUid", &self.dashboard_uid),
            ("alertUid", &self.alert_uid),
            ("type", &self.kind),
        ] {
            if let Some(value) = value {
                query.push((key, value.clone()));
            }
        }
        if let Some(value) = self.match_any {
            query.push(("matchAny", value.to_string()));
        }
        query.extend(self.tags.iter().map(|tag| ("tags", tag.clone())));
    }
}

const SNAPSHOT_FIELDS: &[&str] = &[
    "id",
    "name",
    "key",
    "orgId",
    "userId",
    "external",
    "externalUrl",
    "expires",
    "created",
    "updated",
];

fn snapshot_listing(response: &Value) -> Result<Value, HandError> {
    let rows = response.as_array().ok_or(HandError::InvalidResponse)?;
    Ok(json!(
        rows.iter()
            .map(|row| fields(row, SNAPSHOT_FIELDS))
            .collect::<Vec<_>>()
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DatasourceKind {
    Prometheus,
    Loki,
    Graphite,
    Tempo,
}

impl DatasourceKind {
    fn provider_type(self) -> &'static str {
        match self {
            Self::Prometheus => "prometheus",
            Self::Loki => "loki",
            Self::Graphite => "graphite",
            Self::Tempo => "tempo",
        }
    }

    fn resources_first(self) -> bool {
        matches!(self, Self::Prometheus)
    }

    fn resource_suffix<'a>(self, route: &'a [&'a str]) -> Result<&'a [&'a str], HandError> {
        if self == Self::Loki {
            route.get(3..).ok_or_else(|| invalid("invalid Loki route"))
        } else {
            Ok(route)
        }
    }

    fn supports_fallback(self) -> bool {
        !matches!(self, Self::Tempo)
    }
}

/// Read-only provider request bound to an authorized datasource type and fixed route.
pub(crate) struct DatasourceRead<'a> {
    pub kind: DatasourceKind,
    pub route: &'a [&'a str],
    pub query: &'a [(&'a str, &'a str)],
}

impl<'a> DatasourceRead<'a> {
    pub(crate) fn new(
        kind: DatasourceKind,
        route: &'a [&'a str],
        query: &'a [(&'a str, &'a str)],
    ) -> Self {
        Self { kind, route, query }
    }
}

struct DatasourceRoutes<'a> {
    primary: Vec<&'a str>,
    fallback: Option<Vec<&'a str>>,
}

impl<'a> DatasourceRoutes<'a> {
    fn new(id: &'a str, kind: DatasourceKind, route: &'a [&'a str]) -> Result<Self, HandError> {
        let mut resources = vec!["api", "datasources", "uid", id, "resources"];
        resources.extend_from_slice(kind.resource_suffix(route)?);
        let mut proxy = vec!["api", "datasources", "proxy", "uid", id];
        proxy.extend_from_slice(route);
        if kind.resources_first() {
            return Ok(Self {
                primary: resources,
                fallback: Some(proxy),
            });
        }
        Ok(Self {
            primary: proxy,
            fallback: kind.supports_fallback().then_some(resources),
        })
    }

    async fn get(
        &self,
        client: &briareus_hand_core::JsonHttp,
        query: &[(&str, &str)],
    ) -> Result<Value, HandError> {
        match client.json(Method::GET, &self.primary, query, None).await {
            Err(HandError::UpstreamStatus(code @ (404 | 405))) => {
                let Some(fallback) = &self.fallback else {
                    return Err(HandError::UpstreamStatus(code));
                };
                client.json(Method::GET, fallback, query, None).await
            }
            result => result,
        }
    }
}

impl TempoSearch {
    fn query(&self) -> Result<Vec<(&'static str, String)>, HandError> {
        limit(self.limit)?;
        if self.query.trim().is_empty()
            || self.query.len() > 16384
            || self.spss.is_some_and(|count| count > 100)
        {
            return Err(invalid("invalid TraceQL query or span limit"));
        }
        let (start, end) = bounds(&self.start, &self.end)?;
        let mut query = vec![
            ("q", self.query.clone()),
            ("start", start.to_string()),
            ("end", end.to_string()),
            ("limit", self.limit.to_string()),
        ];
        if let Some(spss) = self.spss {
            query.push(("spss", spss.to_string()));
        }
        Ok(query)
    }
}

impl TempoTrace {
    fn window(&self) -> Result<(i64, i64), HandError> {
        if self.trace_id.len() != 32 || !self.trace_id.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid("trace ID must be 32 hexadecimal characters"));
        }
        match (&self.start, &self.end) {
            (None, None) => Ok((0, 0)),
            (Some(start), Some(end)) => bounds(start, end),
            _ => Err(invalid("provide both start and end")),
        }
    }

    fn query(&self, from: i64, to: i64) -> Value {
        json!({
            "from": (from * 1000).to_string(), "to": (to * 1000).to_string(),
            "queries": [{
                "refId": "A", "datasource": {
                    "uid": self.datasource_uid, "type": "tempo",
                },
                "queryType": "traceId", "query": self.trace_id,
            }],
        })
    }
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
    pub async fn dashboard_version(&self, input: &DashboardVersion) -> Result<Value, HandError> {
        uid(&input.uid)?;
        let Some(version) = input.version else {
            return Ok(current_dashboard_version(
                self.dashboard(&input.account_id, &input.uid).await?,
            ));
        };
        if version == 0 {
            return Err(invalid("version must be positive"));
        }
        let version = version.to_string();
        let route = ["api", "dashboards", "uid", &input.uid, "versions", &version];
        saved_dashboard_version(&self.get(&input.account_id, &route).await?)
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
    pub async fn versions(&self, input: &Versions) -> Result<Value, HandError> {
        uid(&input.uid)?;
        limit(input.limit)?;
        let response = self
            .read_query(
                &input.account_id,
                &["api", "dashboards", "uid", &input.uid, "versions"],
                &[
                    ("limit", &input.limit.to_string()),
                    ("start", &input.start.to_string()),
                ],
            )
            .await?;
        version_history(&response)
    }
    pub async fn dashboard_summary(&self, account: &str, id: &str) -> Result<Value, HandError> {
        let response = self.dashboard(account, id).await?;
        let dashboard = &response["dashboard"];
        if !dashboard.is_object() {
            return Err(HandError::InvalidResponse);
        }
        if response["isV2"] == true {
            return crate::dashboard_native::summary(&response, id);
        }
        classic_dashboard_summary(dashboard)
    }
    pub async fn panel_queries(&self, input: &PanelQueries) -> Result<Value, HandError> {
        let response = self.dashboard(&input.account_id, &input.uid).await?;
        if response["isV2"] == true {
            return crate::dashboard_native::panel_queries(&response, input.panel_id);
        }
        classic_panel_queries(&response["dashboard"], input.panel_id)
    }
    pub async fn annotations(&self, input: &AnnotationSearch) -> Result<Value, HandError> {
        input.validate()?;
        let query = input.query();
        let pairs = query
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect::<Vec<_>>();
        self.read_query(&input.account_id, &["api", "annotations"], &pairs)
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
    pub async fn snapshots(&self, input: &Snapshots) -> Result<Value, HandError> {
        limit(input.limit)?;
        let response = self
            .read_query(
                &input.account_id,
                &["api", "dashboard", "snapshots"],
                &[("query", &input.query), ("limit", &input.limit.to_string())],
            )
            .await?;
        snapshot_listing(&response)
    }
    pub async fn snapshot(&self, p: &SnapshotKey) -> Result<Value, HandError> {
        segment(&p.key)?;
        self.get(&p.account_id, &["api", "snapshots", &p.key]).await
    }
    async fn verified_datasource(
        &self,
        account: &str,
        id: &str,
        kind: DatasourceKind,
    ) -> Result<std::sync::Arc<briareus_hand_core::JsonHttp>, HandError> {
        uid(id)?;
        let client = self.client(account).await?;
        let source = client
            .json(Method::GET, &["api", "datasources", "uid", id], &[], None)
            .await?;
        if source["type"].as_str() != Some(kind.provider_type()) {
            return Err(invalid("datasource type does not match tool"));
        }
        Ok(client)
    }

    // Read-only proxy with an allowlisted datasource type and narrowly scoped HTTP fallback.
    pub(crate) async fn datasource_read(
        &self,
        account: &str,
        id: &str,
        request: DatasourceRead<'_>,
    ) -> Result<Value, HandError> {
        let client = self.verified_datasource(account, id, request.kind).await?;
        let routes = DatasourceRoutes::new(id, request.kind, request.route)?;
        routes.get(&client, request.query).await
    }

    pub async fn prometheus_labels(&self, p: &DatasourceSelector) -> Result<Value, HandError> {
        let data = self
            .datasource_read(
                &p.account_id,
                &p.datasource_uid,
                DatasourceRead::new(DatasourceKind::Prometheus, &["api", "v1", "labels"], &[]),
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
                DatasourceRead::new(
                    DatasourceKind::Prometheus,
                    &["api", "v1", "label", &p.label_name, "values"],
                    &[],
                ),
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
                DatasourceRead::new(
                    DatasourceKind::Prometheus,
                    &["api", "v1", "label", "__name__", "values"],
                    &[],
                ),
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
                DatasourceRead::new(
                    DatasourceKind::Prometheus,
                    &["api", "v1", "metadata"],
                    &[("metric", &p.metric), ("limit", &p.limit.to_string())],
                ),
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
                DatasourceRead::new(
                    DatasourceKind::Loki,
                    &["loki", "api", "v1", "labels"],
                    &[("start", &start.to_string()), ("end", &end.to_string())],
                ),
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
                DatasourceRead::new(
                    DatasourceKind::Loki,
                    &["loki", "api", "v1", "label", &p.label_name, "values"],
                    &[("start", &start.to_string()), ("end", &end.to_string())],
                ),
            )
            .await?;
        label_data(data)
    }
    pub async fn tempo_search(&self, input: &TempoSearch) -> Result<Value, HandError> {
        let query = input.query()?;
        let pairs = query
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect::<Vec<_>>();
        self.datasource_read(
            &input.account_id,
            &input.datasource_uid,
            DatasourceRead::new(DatasourceKind::Tempo, &["api", "search"], &pairs),
        )
        .await
    }
    pub async fn tempo_attributes(&self, p: &TempoAttributes) -> Result<Value, HandError> {
        let (a, b) = bounds(&p.start, &p.end)?;
        self.datasource_read(
            &p.account_id,
            &p.datasource_uid,
            DatasourceRead::new(
                DatasourceKind::Tempo,
                &["api", "v2", "search", "tags"],
                &[
                    ("scope", &p.scope),
                    ("start", &a.to_string()),
                    ("end", &b.to_string()),
                ],
            ),
        )
        .await
    }
    pub async fn tempo_values(&self, p: &TempoValues) -> Result<Value, HandError> {
        segment(&p.name)?;
        let (a, b) = bounds(&p.start, &p.end)?;
        self.datasource_read(
            &p.account_id,
            &p.datasource_uid,
            DatasourceRead::new(
                DatasourceKind::Tempo,
                &["api", "v2", "search", "tag", &p.name, "values"],
                &[
                    ("q", &p.filter_query),
                    ("start", &a.to_string()),
                    ("end", &b.to_string()),
                ],
            ),
        )
        .await
    }
    pub async fn tempo_trace(&self, input: &TempoTrace) -> Result<Value, HandError> {
        let (from, to) = input.window()?;
        uid(&input.datasource_uid)?;
        let client = self.client(&input.account_id).await?;
        let source_route = ["api", "datasources", "uid", input.datasource_uid.as_str()];
        let source = client.json(Method::GET, &source_route, &[], None).await?;
        if source["type"].as_str() != Some("tempo") {
            return Err(invalid("datasource is not Tempo"));
        }
        let query = input.query(from, to);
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

    #[test]
    fn datasource_routing_preserves_provider_priority_and_fallback_scope() {
        let prom = DatasourceRoutes::new(
            "source",
            DatasourceKind::Prometheus,
            &["api", "v1", "labels"],
        )
        .unwrap();
        assert_eq!(
            prom.primary.join("/"),
            "api/datasources/uid/source/resources/api/v1/labels",
        );
        assert_eq!(
            prom.fallback.unwrap().join("/"),
            "api/datasources/proxy/uid/source/api/v1/labels",
        );
    }

    #[test]
    fn loki_resource_strip_and_fallback_are_explicit() {
        let loki = DatasourceRoutes::new(
            "loki",
            DatasourceKind::Loki,
            &["loki", "api", "v1", "labels"],
        )
        .unwrap();
        assert_eq!(
            loki.primary.join("/"),
            "api/datasources/proxy/uid/loki/loki/api/v1/labels"
        );
        assert_eq!(
            loki.fallback.unwrap().join("/"),
            "api/datasources/uid/loki/resources/labels"
        );
    }

    #[test]
    fn invalid_loki_route_fails_without_losing_tempo_absent_fallback() {
        assert!(DatasourceRoutes::new("loki", DatasourceKind::Loki, &["loki", "api"]).is_err());
        let tempo =
            DatasourceRoutes::new("tempo", DatasourceKind::Tempo, &["api", "search"]).unwrap();
        assert_eq!(
            tempo.primary.join("/"),
            "api/datasources/proxy/uid/tempo/api/search"
        );
        assert!(tempo.fallback.is_none());
    }

    #[test]
    fn annotation_search_keeps_repeatable_tags_and_time_bounds() {
        let input: AnnotationSearch = serde_json::from_value(json!({
            "account_id": "account", "limit": 4,
            "from": 10, "to": 20, "dashboardUid": "operations",
            "tags": ["warning", "active"], "matchAny": true,
        }))
        .unwrap();
        input.validate().unwrap();
        let query = input.query();
        assert_eq!(query.iter().filter(|(key, _)| *key == "tags").count(), 2);
        assert!(query.contains(&("dashboardUid", "operations".into())));
        assert!(query.contains(&("matchAny", "true".into())));
    }

    #[test]
    fn tempo_trace_requires_complete_time_window_and_hex_id() {
        let input: TempoTrace = serde_json::from_value(json!({
            "account_id": "account", "datasourceUid": "tempo",
            "trace_id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "start": "2026-12-01T00:00:00Z", "end": "2026-12-02T00:00:00Z",
        }))
        .unwrap();
        let (start, end) = input.window().unwrap();
        assert!(start < end);
        assert_eq!(
            input.query(start, end)["queries"][0]["query"],
            input.trace_id
        );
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
fn create_annotation_body(input: &AnnotationCreate) -> Result<Value, HandError> {
    if input.text.trim().is_empty() {
        return Err(invalid("annotation text is required"));
    }
    if let Some(id) = &input.dashboard_uid {
        uid(id)?;
    }
    validate_annotation(
        Some(&input.text),
        Some(&input.tags),
        input.time,
        input.time_end,
        input.data.as_ref(),
    )?;
    Ok(provided(json!({
        "dashboardUID": input.dashboard_uid, "panelId": input.panel_id,
        "time": input.time, "timeEnd": input.time_end, "tags": input.tags,
        "text": input.text, "data": input.data,
    })))
}

fn update_annotation_body(input: &AnnotationUpdate) -> Result<Value, HandError> {
    if input.id == 0 {
        return Err(invalid("annotation ID must be positive"));
    }
    validate_annotation(
        input.text.as_deref(),
        input.tags.as_deref(),
        input.time,
        input.time_end,
        input.data.as_ref(),
    )?;
    let body = provided(json!({
        "text": input.text, "time": input.time, "timeEnd": input.time_end,
        "tags": input.tags, "data": input.data,
    }));
    if body.as_object().is_none_or(|value| value.is_empty()) {
        return Err(invalid("at least one field must be provided"));
    }
    Ok(body)
}

impl TempoMetrics {
    fn window(&self) -> Result<(i64, i64), HandError> {
        if !matches!(self.query_type.as_str(), "range" | "instant")
            || self.query.trim().is_empty()
            || self.query.len() > 16384
        {
            return Err(invalid("invalid TraceQL metrics query or type"));
        }
        bounds(&self.start, &self.end)
    }

    fn endpoint(&self) -> &'static str {
        if self.query_type == "instant" {
            "query"
        } else {
            "query_range"
        }
    }
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn create_annotation(&self, input: &AnnotationCreate) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        let body = create_annotation_body(input)?;
        self.client(&input.account_id)
            .await?
            .json(Method::POST, &["api", "annotations"], &[], Some(&body))
            .await
    }
    pub async fn update_annotation(&self, input: &AnnotationUpdate) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        let body = update_annotation_body(input)?;
        self.client(&input.account_id)
            .await?
            .json(
                Method::PATCH,
                &["api", "annotations", &input.id.to_string()],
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
    pub async fn tempo_metrics(&self, input: &TempoMetrics) -> Result<Value, HandError> {
        let (start, end) = input.window()?;
        let from = (i128::from(start) * 1_000_000_000).to_string();
        let to = (i128::from(end) * 1_000_000_000).to_string();
        self.datasource_read(
            &input.account_id,
            &input.datasource_uid,
            DatasourceRead::new(
                DatasourceKind::Tempo,
                &["api", "metrics", input.endpoint()],
                &[("q", &input.query), ("start", &from), ("end", &to)],
            ),
        )
        .await
    }
}
