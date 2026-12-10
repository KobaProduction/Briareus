//! Database Observability app API, adapted from upstream tools/dbo11y.go.
use crate::{
    cloud::range,
    grafana::{GrafanaApi, invalid},
};
use briareus_hand_core::{AccountDirectory, HandError, http::ApiSegment};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DboParams {
    pub account_id: String,
    #[serde(default)]
    pub operation: String,
    #[serde(default)]
    pub server_id: String,
    #[serde(default)]
    pub query_id: String,
    #[serde(default)]
    pub instance: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub engine_version: String,
    #[serde(default)]
    pub db_instance_identifier: String,
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub provider_account: String,
    #[serde(default)]
    pub provider_region: String,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub datasource: String,
    #[serde(default)]
    pub loki: String,
    #[serde(default)]
    pub step: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub status: Vec<String>,
    #[serde(default)]
    pub severity: Vec<String>,
    #[serde(default)]
    pub category: Vec<String>,
    #[serde(default, rename = "type")]
    pub recommendation_type: Vec<String>,
    #[serde(default)]
    pub scope: Vec<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub env: String,
    #[serde(default)]
    pub site: String,
    #[serde(default)]
    pub sort: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<usize>,
}
fn resource(v: &str) -> Result<&str, HandError> {
    if v.trim().is_empty()
        || v.len() > 512
        || v.contains(['/', '\\'])
        || matches!(v, "." | "..")
        || v.chars().any(char::is_control)
    {
        return Err(invalid("invalid database observability identifier"));
    }
    Ok(v)
}
fn label(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 128
        && v.bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}
fn set(q: &mut BTreeMap<String, String>, k: &str, v: &str) -> Result<(), HandError> {
    if v.len() > 4096 {
        return Err(invalid("database observability parameter too long"));
    }
    if !v.is_empty() {
        q.insert(k.into(), v.into());
    }
    Ok(())
}
fn limit(value: Option<usize>, def: usize, cap: usize) -> Result<usize, HandError> {
    let n = value.unwrap_or(def);
    if !(1..=cap).contains(&n) {
        return Err(invalid("invalid result limit"));
    }
    Ok(n)
}
fn list_labels(p: &DboParams, q: &mut BTreeMap<String, String>) -> Result<(), HandError> {
    if p.labels.len() > 50 {
        return Err(invalid("too many labels"));
    }
    for (key, value) in &p.labels {
        if !label(key) || matches!(key.as_str(), "from" | "to" | "datasource") {
            return Err(invalid("invalid label name"));
        }
        set(q, key, value)?;
    }
    Ok(())
}

fn included_recommendation_fields(p: &DboParams) -> Result<String, HandError> {
    if p.include
        .iter()
        .any(|v| !matches!(v.as_str(), "content" | "queries" | "next_steps"))
    {
        return Err(invalid("invalid recommendation include"));
    }
    Ok(p.include
        .iter()
        .map(|value| {
            if value == "next_steps" {
                "requests"
            } else {
                value.as_str()
            }
        })
        .collect::<Vec<_>>()
        .join(","))
}

fn list_filters(p: &DboParams, q: &mut BTreeMap<String, String>) -> Result<(), HandError> {
    list_labels(p, q)?;
    for (key, value) in [
        ("server_id", &p.server_id),
        ("instance", &p.instance),
        ("engine", &p.engine),
        ("engine_version", &p.engine_version),
        ("db_instance_identifier", &p.db_instance_identifier),
        ("provider_name", &p.provider_name),
        ("provider_account", &p.provider_account),
        ("provider_region", &p.provider_region),
    ] {
        set(q, key, value)?;
    }
    Ok(())
}

fn loki_with_limit(p: &DboParams, q: &mut BTreeMap<String, String>) -> Result<(), HandError> {
    set(q, "loki", &p.loki)?;
    set(q, "limit", &limit(p.limit, 10, 100)?.to_string())
}

fn instance_detail<'a>(
    p: &'a DboParams,
    q: &mut BTreeMap<String, String>,
) -> Result<Vec<&'a str>, HandError> {
    let server = resource(&p.server_id)?;
    match p.operation.as_str() {
        "sessions" => Ok(vec!["instances", server, "sessions"]),
        "wait_events" => {
            loki_with_limit(p, q)?;
            Ok(vec!["instances", server, "wait-events"])
        }
        _ => Err(invalid("operation must be sessions or wait_events")),
    }
}

fn top_queries<'a>(
    p: &'a DboParams,
    q: &mut BTreeMap<String, String>,
) -> Result<Vec<&'a str>, HandError> {
    let server = resource(&p.server_id)?;
    loki_with_limit(p, q)?;
    Ok(vec!["instances", server, "queries"])
}

fn query_detail_suffix(
    p: &DboParams,
    q: &mut BTreeMap<String, String>,
) -> Result<&'static str, HandError> {
    match p.operation.as_str() {
        "samples" => {
            set(q, "limit", &limit(p.limit, 5, 100)?.to_string())?;
            Ok("samples")
        }
        "explain_plan" => Ok("explain-plan"),
        "wait_events" => Ok("wait-events"),
        "schema" => Ok("schema"),
        "timeline" => {
            set(q, "step", &p.step)?;
            Ok("timeline")
        }
        _ => Err(invalid("unsupported query detail operation")),
    }
}

fn query_detail_path<'a>(
    p: &'a DboParams,
    q: &mut BTreeMap<String, String>,
) -> Result<Vec<&'a str>, HandError> {
    let mut path = vec![
        "instances",
        resource(&p.server_id)?,
        "queries",
        resource(&p.query_id)?,
    ];
    set(q, "database", &p.database)?;
    set(q, "engine", &p.engine)?;
    path.push(query_detail_suffix(p, q)?);
    if p.operation != "timeline" {
        q.remove("datasource");
        set(q, "loki", &p.loki)?;
    }
    Ok(path)
}

fn recommendation_includes(
    p: &DboParams,
    q: &mut BTreeMap<String, String>,
) -> Result<(), HandError> {
    let cap = if p.include.is_empty() { 100 } else { 10 };
    set(q, "limit", &limit(p.limit, 10, cap)?.to_string())?;
    set(q, "include", &included_recommendation_fields(p)?)
}

fn recommendation_categories(
    p: &DboParams,
    q: &mut BTreeMap<String, String>,
) -> Result<(), HandError> {
    for (key, values) in [
        ("status", &p.status),
        ("severity", &p.severity),
        ("category", &p.category),
        ("type", &p.recommendation_type),
        ("scope", &p.scope),
    ] {
        if values.len() > 30 || values.iter().any(|v| v.contains(',') || v.len() > 128) {
            return Err(invalid("invalid recommendation filter"));
        }
        set(q, key, &values.join(","))?;
    }
    Ok(())
}

fn recommendation_scope(p: &DboParams, q: &mut BTreeMap<String, String>) -> Result<(), HandError> {
    for (key, value) in [
        ("server_id", &p.server_id),
        ("service", &p.service),
        ("env", &p.env),
        ("site", &p.site),
        ("instance", &p.instance),
        ("db_instance_identifier", &p.db_instance_identifier),
        ("database", &p.database),
        ("query_id", &p.query_id),
        ("sort", &p.sort),
    ] {
        set(q, key, value)?;
    }
    Ok(())
}

fn recommendations(
    p: &DboParams,
    q: &mut BTreeMap<String, String>,
) -> Result<Vec<&'static str>, HandError> {
    recommendation_includes(p, q)?;
    recommendation_categories(p, q)?;
    recommendation_scope(p, q)?;
    Ok(vec!["recommendations"])
}

fn route<'a>(
    p: &'a DboParams,
    tool: &str,
    q: &mut BTreeMap<String, String>,
) -> Result<Vec<&'a str>, HandError> {
    set(q, "datasource", &p.datasource)?;
    match tool {
        "list" => {
            list_filters(p, q)?;
            Ok(vec!["instances"])
        }
        "get" => Ok(vec!["instances", resource(&p.server_id)?]),
        "detail" => instance_detail(p, q),
        "queries" => top_queries(p, q),
        "query_detail" => query_detail_path(p, q),
        "recommendations" => recommendations(p, q),
        _ => Err(HandError::Configuration),
    }
}
const DB_ROOT: [&str; 6] = [
    "api",
    "plugins",
    "grafana-dbo11y-app",
    "resources",
    "api",
    "v1",
];

fn time_range_query(p: &DboParams, q: &mut BTreeMap<String, String>) -> Result<(), HandError> {
    if p.from.is_none() && p.to.is_none() {
        return Ok(());
    }
    let (a, b) = range(p.from.as_deref(), p.to.as_deref())?;
    if p.from.is_some() {
        set(q, "from", &a.to_string())?;
    }
    if p.to.is_some() {
        set(q, "to", &b.to_string())?;
    }
    Ok(())
}

fn db_segments<'a>(path: &[&'a str]) -> Vec<ApiSegment<'a>> {
    let mut segments = DB_ROOT
        .into_iter()
        .map(ApiSegment::Literal)
        .collect::<Vec<_>>();
    segments.extend(path.iter().copied().map(ApiSegment::Opaque));
    segments
}

fn db_data(p: &DboParams, tool: &str, response: &Value) -> Result<Value, HandError> {
    let data = response.get("data").ok_or(HandError::InvalidResponse)?;
    if tool != "list" {
        return Ok(data.clone());
    }
    let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
    let n = limit(p.limit, 50, 200)?;
    Ok(json!({
        "instances": rows.iter().take(n).collect::<Vec<_>>(),
        "total": rows.len(),
        "returned": rows.len().min(n),
        "truncated": rows.len() > n
    }))
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn dbo11y(&self, p: &DboParams, tool: &str) -> Result<Value, HandError> {
        let mut q = BTreeMap::new();
        let path = route(p, tool, &mut q)?;
        time_range_query(p, &mut q)?;
        let segments = db_segments(&path);
        let query = q
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect::<Vec<_>>();
        let c = self.client(&p.account_id).await?;
        let response = c
            .json_response(Method::GET, &segments, &query, None)
            .await?
            .body;
        db_data(p, tool, &response)
    }
}

#[cfg(test)]
mod route_contracts {
    use super::*;

    fn request() -> DboParams {
        serde_json::from_value(json!({"account_id": "fixture"}))
            .expect("valid database observability request")
    }

    #[test]
    fn listing_keeps_explicit_filters_and_rejects_reserved_labels() {
        let mut p = request();
        p.labels.insert("cluster".into(), "production".into());
        p.provider_name = "cloud".into();
        let mut q = BTreeMap::new();
        assert_eq!(route(&p, "list", &mut q).unwrap(), vec!["instances"]);
        assert_eq!(q.get("cluster").unwrap(), "production");
        assert_eq!(q.get("provider_name").unwrap(), "cloud");
        p.labels.insert("datasource".into(), "override".into());
        assert!(route(&p, "list", &mut BTreeMap::new()).is_err());
    }

    #[test]
    fn details_and_query_routes_keep_provider_specific_paths() {
        let mut p = request();
        p.server_id = "server".into();
        p.query_id = "query".into();
        p.operation = "wait_events".into();
        p.datasource = "ds".into();
        let mut q = BTreeMap::new();
        assert_eq!(
            route(&p, "detail", &mut q).unwrap(),
            vec!["instances", "server", "wait-events"]
        );
        assert_eq!(q.get("limit").unwrap(), "10");
        q.clear();
        assert_eq!(
            route(&p, "query_detail", &mut q).unwrap(),
            vec!["instances", "server", "queries", "query", "wait-events"]
        );
        assert!(!q.contains_key("datasource"));
    }

    #[test]
    fn query_timeline_keeps_datasource_and_step() {
        let mut p = request();
        p.server_id = "server".into();
        p.query_id = "query".into();
        p.operation = "timeline".into();
        p.datasource = "selected".into();
        p.step = "5m".into();
        let mut q = BTreeMap::new();
        assert!(route(&p, "query_detail", &mut q).is_ok());
        assert_eq!(q.get("datasource").unwrap(), "selected");
        assert_eq!(q.get("step").unwrap(), "5m");
    }

    #[test]
    fn recommendations_keep_upstream_include_mapping_and_caps() {
        let mut p = request();
        p.include = vec!["next_steps".into(), "queries".into()];
        p.status = vec!["open".into()];
        let mut q = BTreeMap::new();
        assert_eq!(
            route(&p, "recommendations", &mut q).unwrap(),
            vec!["recommendations"]
        );
        assert_eq!(q.get("include").unwrap(), "requests,queries");
        assert_eq!(q.get("status").unwrap(), "open");
        p.limit = Some(11);
        assert!(route(&p, "recommendations", &mut BTreeMap::new()).is_err());
    }

    #[test]
    fn invalid_identifiers_filters_and_unknown_tools_fail_closed() {
        let mut p = request();
        p.server_id = "../cross-project".into();
        assert!(route(&p, "get", &mut BTreeMap::new()).is_err());
        p.server_id = "valid".into();
        p.status = vec!["invalid,compound".into()];
        assert!(route(&p, "recommendations", &mut BTreeMap::new()).is_err());
        assert!(route(&p, "unpublished_operation", &mut BTreeMap::new()).is_err());
    }

    #[test]
    fn list_result_projection_preserves_count_and_truncation() {
        let mut p = request();
        p.limit = Some(2);
        let wire = json!({"data": [1, 2, 3]});
        let data = db_data(&p, "list", &wire).unwrap();
        assert_eq!(data["instances"], json!([1, 2]));
        assert_eq!(data["total"], 3);
        assert_eq!(data["returned"], 2);
        assert_eq!(data["truncated"], json!(true));
        assert_eq!(db_data(&p, "get", &wire).unwrap(), json!([1, 2, 3]));
    }
}
