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
fn route<'a>(
    p: &'a DboParams,
    tool: &str,
    q: &mut BTreeMap<String, String>,
) -> Result<Vec<&'a str>, HandError> {
    set(q, "datasource", &p.datasource)?;
    let mut path = vec!["instances"];
    match tool {
        "list" => {
            if p.labels.len() > 50 {
                return Err(invalid("too many labels"));
            }
            for (k, v) in &p.labels {
                if !label(k) || matches!(k.as_str(), "from" | "to" | "datasource") {
                    return Err(invalid("invalid label name"));
                }
                set(q, k, v)?;
            }
            for (k, v) in [
                ("server_id", &p.server_id),
                ("instance", &p.instance),
                ("engine", &p.engine),
                ("engine_version", &p.engine_version),
                ("db_instance_identifier", &p.db_instance_identifier),
                ("provider_name", &p.provider_name),
                ("provider_account", &p.provider_account),
                ("provider_region", &p.provider_region),
            ] {
                set(q, k, v)?;
            }
        }
        "get" => path.push(resource(&p.server_id)?),
        "detail" => {
            path.push(resource(&p.server_id)?);
            match p.operation.as_str() {
                "sessions" => path.push("sessions"),
                "wait_events" => {
                    path.push("wait-events");
                    set(q, "loki", &p.loki)?;
                    set(q, "limit", &limit(p.limit, 10, 100)?.to_string())?;
                }
                _ => return Err(invalid("operation must be sessions or wait_events")),
            }
        }
        "queries" => {
            path.extend([resource(&p.server_id)?, "queries"]);
            set(q, "loki", &p.loki)?;
            set(q, "limit", &limit(p.limit, 10, 100)?.to_string())?;
        }
        "query_detail" => {
            path.extend([resource(&p.server_id)?, "queries", resource(&p.query_id)?]);
            set(q, "database", &p.database)?;
            set(q, "engine", &p.engine)?;
            match p.operation.as_str() {
                "samples" => {
                    path.push("samples");
                    set(q, "limit", &limit(p.limit, 5, 100)?.to_string())?;
                }
                "explain_plan" => path.push("explain-plan"),
                "wait_events" => path.push("wait-events"),
                "schema" => path.push("schema"),
                "timeline" => {
                    path.push("timeline");
                    set(q, "step", &p.step)?;
                }
                _ => return Err(invalid("unsupported query detail operation")),
            }
            if p.operation != "timeline" {
                q.remove("datasource");
                set(q, "loki", &p.loki)?;
            }
        }
        "recommendations" => {
            path = vec!["recommendations"];
            let cap = if p.include.is_empty() { 100 } else { 10 };
            set(q, "limit", &limit(p.limit, 10, cap)?.to_string())?;
            if p.include
                .iter()
                .any(|v| !matches!(v.as_str(), "content" | "queries" | "next_steps"))
            {
                return Err(invalid("invalid recommendation include"));
            }
            let include = p
                .include
                .iter()
                .map(|s| {
                    if s == "next_steps" {
                        "requests"
                    } else {
                        s.as_str()
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            set(q, "include", &include)?;
            for (k, v) in [
                ("status", &p.status),
                ("severity", &p.severity),
                ("category", &p.category),
                ("type", &p.recommendation_type),
                ("scope", &p.scope),
            ] {
                if v.len() > 30 || v.iter().any(|x| x.contains(',') || x.len() > 128) {
                    return Err(invalid("invalid recommendation filter"));
                }
                set(q, k, &v.join(","))?;
            }
            for (k, v) in [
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
                set(q, k, v)?;
            }
        }
        _ => return Err(HandError::Configuration),
    }
    Ok(path)
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn dbo11y(&self, p: &DboParams, tool: &str) -> Result<Value, HandError> {
        let mut q = BTreeMap::new();
        let path = route(p, tool, &mut q)?;
        if p.from.is_some() || p.to.is_some() {
            let (a, b) = range(p.from.as_deref(), p.to.as_deref())?;
            if p.from.is_some() {
                set(&mut q, "from", &a.to_string())?;
            }
            if p.to.is_some() {
                set(&mut q, "to", &b.to_string())?;
            }
        }
        let mut segments = [
            "api",
            "plugins",
            "grafana-dbo11y-app",
            "resources",
            "api",
            "v1",
        ]
        .into_iter()
        .map(ApiSegment::Literal)
        .collect::<Vec<_>>();
        segments.extend(path.iter().map(|v| ApiSegment::Opaque(v)));
        let query = q
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect::<Vec<_>>();
        let c = self.client(&p.account_id).await?;
        let response = c
            .json_response(Method::GET, &segments, &query, None)
            .await?
            .body;
        let data = response.get("data").ok_or(HandError::InvalidResponse)?;
        if tool == "list" {
            let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
            let n = limit(p.limit, 50, 200)?;
            return Ok(
                json!({"instances":rows.iter().take(n).collect::<Vec<_>>(),"total":rows.len(),"returned":rows.len().min(n),"truncated":rows.len()>n}),
            );
        }
        Ok(data.clone())
    }
}
