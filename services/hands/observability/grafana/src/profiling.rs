//! Pyroscope Connect JSON discovery and native Grafana profiling queries.
use crate::{
    cloud::{query, range, typed_client},
    grafana::{GrafanaApi, invalid},
};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
const KIND: &str = "grafana-pyroscope-datasource";
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PyroDiscovery {
    pub account_id: String,
    pub data_source_uid: String,
    pub name: Option<String>,
    pub matchers: Option<String>,
    pub start_rfc_3339: Option<String>,
    pub end_rfc_3339: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PyroQuery {
    pub account_id: String,
    pub data_source_uid: String,
    pub profile_type: String,
    #[serde(default = "both")]
    pub query_type: String,
    #[serde(default = "table")]
    pub format: String,
    pub matchers: Option<String>,
    pub start_rfc_3339: Option<String>,
    pub end_rfc_3339: Option<String>,
    #[serde(default)]
    pub group_by: Vec<String>,
    pub step: Option<f64>,
    pub max_node_depth: Option<u32>,
}
fn both() -> String {
    "both".into()
}
fn table() -> String {
    "table".into()
}
fn matcher(s: Option<&str>) -> Result<String, HandError> {
    let s = s.unwrap_or("{}").trim();
    if s.len() > 8192 {
        return Err(invalid("matcher too long"));
    }
    Ok(if s.starts_with('{') && s.ends_with('}') {
        s.into()
    } else {
        format!("{{{s}}}")
    })
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn pyroscope_discovery(
        &self,
        p: &PyroDiscovery,
        operation: &str,
    ) -> Result<Value, HandError> {
        let (a, b) = range(p.start_rfc_3339.as_deref(), p.end_rfc_3339.as_deref())?;
        // Protobuf JSON represents int64 as decimal strings.
        let mut body = json!({"start":a.to_string(),"end":b.to_string()});
        match operation {
            "LabelNames" | "LabelValues" => {
                body["matchers"] = json!([matcher(p.matchers.as_deref())?]);
                if operation == "LabelValues" {
                    let n = p
                        .name
                        .as_deref()
                        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
                        .ok_or_else(|| invalid("label name required"))?;
                    body["name"] = json!(n);
                }
            }
            "ProfileTypes" => {}
            _ => return Err(HandError::Configuration),
        }
        let c = typed_client(self, &p.account_id, &p.data_source_uid, KIND).await?;
        let v = c
            .json(
                Method::POST,
                &[
                    "api",
                    "datasources",
                    "proxy",
                    "uid",
                    &p.data_source_uid,
                    "querier.v1.QuerierService",
                    operation,
                ],
                &[],
                Some(&body),
            )
            .await?;
        if operation == "ProfileTypes" {
            let rows = v["profileTypes"].as_array().cloned().unwrap_or_default();
            let types = rows
                .iter()
                .map(|r| {
                    [
                        "name",
                        "sampleType",
                        "sampleUnit",
                        "periodType",
                        "periodUnit",
                    ]
                    .iter()
                    .map(|k| r[*k].as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(":")
                })
                .collect::<Vec<_>>();
            return Ok(json!(types));
        }
        if v["names"].is_null() {
            return Ok(json!([]));
        }
        if !v["names"].is_array() {
            return Err(HandError::InvalidResponse);
        }
        Ok(v["names"].clone())
    }
    pub async fn pyroscope_query(&self, p: &PyroQuery) -> Result<Value, HandError> {
        if !matches!(p.query_type.as_str(), "profile" | "metrics" | "both")
            || p.format != "table"
            || p.profile_type.split(':').count() != 5
            || p.profile_type.len() > 512
            || p.group_by.len() > 20
            || p.group_by.iter().any(|v| v.len() > 256)
            || p.max_node_depth.is_some()
        {
            return Err(invalid(
                "supported profile format is native frames; DOT and table node limits are not yet supported",
            ));
        }
        let t = range(p.start_rfc_3339.as_deref(), p.end_rfc_3339.as_deref())?;
        let step = p.step.unwrap_or(((t.1 - t.0) as f64 / 50_000.0).max(15.0));
        if !step.is_finite()
            || step <= 0.0
            || step > 86400.0
            || ((t.1 - t.0) as f64 / 1000.0 / step).ceil() > 1000.0
        {
            return Err(invalid("invalid profiling step or point limit"));
        }
        let c = typed_client(self, &p.account_id, &p.data_source_uid, KIND).await?;
        let mut result = json!({"query_type":p.query_type,"format":"grafana_frames"});
        for kind in ["profile", "metrics"] {
            if p.query_type != "both" && p.query_type != kind {
                continue;
            }
            let mut model = json!({"queryType":kind,"profileTypeId":p.profile_type,"labelSelector":matcher(p.matchers.as_deref())?,"groupBy":p.group_by});
            if kind == "metrics" {
                model["intervalMs"] = json!((step * 1000.0).round() as i64);
                model["maxDataPoints"] =
                    json!(((t.1 - t.0) as f64 / 1000.0 / step).ceil() as u64 + 1);
            }
            result[kind] = query(&c, &p.data_source_uid, KIND, t, model).await?;
        }
        Ok(result)
    }
}
