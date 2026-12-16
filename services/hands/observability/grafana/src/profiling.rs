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
fn pyroscope_discovery_body(
    input: &PyroDiscovery,
    operation: &str,
    time: (i64, i64),
) -> Result<Value, HandError> {
    let mut body = json!({"start":time.0.to_string(),"end":time.1.to_string()});
    match operation {
        "LabelNames" | "LabelValues" => {
            body["matchers"] = json!([matcher(input.matchers.as_deref())?]);
            if operation == "LabelValues" {
                let name = input
                    .name
                    .as_deref()
                    .filter(|value| !value.trim().is_empty() && value.len() <= 256)
                    .ok_or_else(|| invalid("label name required"))?;
                body["name"] = json!(name);
            }
        }
        "ProfileTypes" => {}
        _ => return Err(HandError::Configuration),
    }
    Ok(body)
}

fn profile_type_names(response: &Value) -> Vec<String> {
    response["profileTypes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            [
                "name",
                "sampleType",
                "sampleUnit",
                "periodType",
                "periodUnit",
            ]
            .iter()
            .map(|key| row[*key].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join(":")
        })
        .collect()
}

fn pyroscope_discovery_result(response: Value, operation: &str) -> Result<Value, HandError> {
    if operation == "ProfileTypes" {
        return Ok(json!(profile_type_names(&response)));
    }
    if response["names"].is_null() {
        return Ok(json!([]));
    }
    if !response["names"].is_array() {
        return Err(HandError::InvalidResponse);
    }
    Ok(response["names"].clone())
}

fn validate_pyroscope_profile(input: &PyroQuery) -> Result<(), HandError> {
    if !matches!(input.query_type.as_str(), "profile" | "metrics" | "both")
        || input.format != "table"
        || input.profile_type.split(':').count() != 5
        || input.profile_type.len() > 512
        || input.group_by.len() > 20
        || input.group_by.iter().any(|value| value.len() > 256)
        || input.max_node_depth.is_some()
    {
        return Err(invalid(
            "supported profile format is native frames; DOT and table node limits are not yet supported",
        ));
    }
    Ok(())
}

fn validate_pyroscope_step(step: f64, time: (i64, i64)) -> Result<(), HandError> {
    if !step.is_finite()
        || step <= 0.0
        || step > 86400.0
        || ((time.1 - time.0) as f64 / 1000.0 / step).ceil() > 1000.0
    {
        return Err(invalid("invalid profiling step or point limit"));
    }
    Ok(())
}

fn pyroscope_query_window(input: &PyroQuery) -> Result<((i64, i64), f64), HandError> {
    validate_pyroscope_profile(input)?;
    let time = range(
        input.start_rfc_3339.as_deref(),
        input.end_rfc_3339.as_deref(),
    )?;
    let step = input
        .step
        .unwrap_or(((time.1 - time.0) as f64 / 50_000.0).max(15.0));
    validate_pyroscope_step(step, time)?;
    Ok((time, step))
}

fn pyroscope_query_model(
    input: &PyroQuery,
    kind: &str,
    step: f64,
    time: (i64, i64),
) -> Result<Value, HandError> {
    let mut model = json!({
        "queryType":kind, "profileTypeId":input.profile_type,
        "labelSelector":matcher(input.matchers.as_deref())?,
        "groupBy":input.group_by,
    });
    if kind == "metrics" {
        model["intervalMs"] = json!((step * 1000.0).round() as i64);
        model["maxDataPoints"] =
            json!(((time.1 - time.0) as f64 / 1000.0 / step).ceil() as u64 + 1);
    }
    Ok(model)
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn pyroscope_discovery(
        &self,
        input: &PyroDiscovery,
        operation: &str,
    ) -> Result<Value, HandError> {
        let time = range(
            input.start_rfc_3339.as_deref(),
            input.end_rfc_3339.as_deref(),
        )?;
        let body = pyroscope_discovery_body(input, operation, time)?;
        let client = typed_client(self, &input.account_id, &input.data_source_uid, KIND).await?;
        let path = [
            "api",
            "datasources",
            "proxy",
            "uid",
            &input.data_source_uid,
            "querier.v1.QuerierService",
            operation,
        ];
        let response = client.json(Method::POST, &path, &[], Some(&body)).await?;
        pyroscope_discovery_result(response, operation)
    }
    pub async fn pyroscope_query(&self, input: &PyroQuery) -> Result<Value, HandError> {
        let (time, step) = pyroscope_query_window(input)?;
        let client = typed_client(self, &input.account_id, &input.data_source_uid, KIND).await?;
        let mut result = json!({"query_type":input.query_type,"format":"grafana_frames"});
        for kind in ["profile", "metrics"] {
            if input.query_type != "both" && input.query_type != kind {
                continue;
            }
            let model = pyroscope_query_model(input, kind, step, time)?;
            result[kind] = query(&client, &input.data_source_uid, KIND, time, model).await?;
        }
        Ok(result)
    }
}
