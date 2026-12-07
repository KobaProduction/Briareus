//! Configuration generation, examples, Asserts and bounded panel execution.
use crate::{
    cloud::range,
    grafana::{GrafanaApi, invalid},
    queries::{LokiQuery, PrometheusQuery},
    upstream::PanelQueries,
};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Examples {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub datasource_type: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Alloy {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub approved_labels: Vec<String>,
    #[serde(default)]
    pub required_labels: Vec<String>,
    #[serde(default)]
    pub normalize_log_level: bool,
    pub component_name: Option<String>,
    pub forward_to: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Assertions {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub start_time: String,
    pub end_time: String,
    pub entity_type: String,
    pub entity_name: String,
    pub env: Option<String>,
    pub site: Option<String>,
    pub namespace: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunPanel {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub dashboard_uid: String,
    pub panel_ids: Vec<i64>,
    pub query_index: Option<usize>,
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    pub datasource_uid: Option<String>,
    pub datasource_type: Option<String>,
}
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
}
fn alloy(p: &Alloy) -> Result<Value, HandError> {
    if p.approved_labels.is_empty()
        || p.approved_labels.len() + p.required_labels.len() > 100
        || p.approved_labels
            .iter()
            .chain(&p.required_labels)
            .any(|s| !identifier(s))
    {
        return Err(invalid(
            "valid approved and required label names are required",
        ));
    }
    let name = p.component_name.as_deref().unwrap_or("enforce_labels");
    let forward = p
        .forward_to
        .as_deref()
        .unwrap_or("loki.write.default.receiver");
    if !identifier(name)
        || forward.split('.').count() != 4
        || !forward.split('.').all(identifier)
        || !forward.starts_with("loki.")
        || !forward.ends_with(".receiver")
    {
        return Err(invalid("invalid Alloy component or receiver reference"));
    }
    let mut result = format!(
        "loki.process {} {{\n  forward_to = [{}]\n",
        json!(name),
        forward
    );
    if p.normalize_log_level {
        for (regex, to) in [
            ("^(?i)I(nfo)?$", "info"),
            ("^(?i)W(arn(ing)?)?$", "warn"),
            ("^(?i)E(rr(or)?)?$", "error"),
            ("^(?i)D(ebug)?$", "debug"),
        ] {
            result.push_str(&format!("  stage.replace {{\n    source = \"level\"\n    expression = {}\n    replace = {}\n  }}\n",json!(regex),json!(to)));
        }
        result.push_str("  stage.labels {\n    values = { level = \"\" }\n  }\n");
    }
    for label in &p.required_labels {
        result.push_str(&format!("  stage.template {{\n    source = {}\n    template = \"{{{{ if .Value }}}}{{{{ .Value }}}}{{{{ else }}}}unknown{{{{ end }}}}\"\n  }}\n  stage.labels {{\n    values = {{ {} = \"\" }}\n  }}\n",json!(label),label));
    }
    let labels = p
        .approved_labels
        .iter()
        .chain(&p.required_labels)
        .collect::<BTreeSet<_>>();
    result.push_str(&format!(
        "  stage.label_keep {{\n    values = {}\n  }}\n}}\n",
        json!(labels)
    ));
    Ok(
        json!({"alloy":result,"notes":["Only approved and required labels are kept; review the snippet before applying it."]}),
    )
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn examples(&self, p: &Examples) -> Result<Value, HandError> {
        self.connection(&p.account_id).await?;
        let kind = p.datasource_type.to_lowercase();
        let kind = kind.strip_prefix("grafana-").unwrap_or(&kind);
        let kind = kind.strip_suffix("-datasource").unwrap_or(kind);
        let data: Value = serde_json::from_str(include_str!("query_examples.json"))
            .map_err(|_| HandError::Configuration)?;
        let examples = data
            .get(kind)
            .ok_or_else(|| invalid("unsupported datasource type"))?;
        Ok(json!({"datasourceType":kind,"examples":examples}))
    }
    pub async fn alloy_config(&self, p: &Alloy) -> Result<Value, HandError> {
        self.connection(&p.account_id).await?;
        alloy(p)
    }
    pub async fn assertions(&self, p: &Assertions) -> Result<Value, HandError> {
        if p.entity_type.trim().is_empty()
            || p.entity_name.trim().is_empty()
            || [&p.entity_type, &p.entity_name]
                .iter()
                .any(|s| s.len() > 512)
        {
            return Err(invalid("entity type and name required"));
        }
        let (a, b) = range(Some(&p.start_time), Some(&p.end_time))?;
        let scope = [
            ("env", &p.env),
            ("site", &p.site),
            ("namespace", &p.namespace),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| (k.to_owned(), json!(v))))
        .collect::<serde_json::Map<_, _>>();
        let body = json!({"startTime":a,"endTime":b,"entityKeys":[{"name":p.entity_name,"type":p.entity_type,"scope":scope}],"suggestionSrcEntities":[],"alertCategories":["saturation","amend","anomaly","failure","error"]});
        self.client(&p.account_id)
            .await?
            .json(
                Method::POST,
                &[
                    "api",
                    "plugins",
                    "grafana-asserts-app",
                    "resources",
                    "asserts",
                    "api-server",
                    "v1",
                    "assertions",
                    "llm-summary",
                ],
                &[],
                Some(&body),
            )
            .await
    }
    pub async fn run_panel(
        &self,
        p: &RunPanel,
        policy: &crate::policy::Policy,
    ) -> Result<Value, HandError> {
        if p.panel_ids.is_empty()
            || p.panel_ids.len() > 10
            || p.panel_ids.iter().any(|id| *id < 0)
            || p.panel_ids.iter().collect::<BTreeSet<_>>().len() != p.panel_ids.len()
            || !p.variables.is_empty()
            || p.datasource_type.is_some()
        {
            return Err(invalid(
                "1..10 unique panel IDs required; variable interpolation and type fallback are not supported",
            ));
        }
        let (a, b) = range(p.start.as_deref(), p.end.as_deref())?;
        let time = |v: i64| {
            chrono::DateTime::from_timestamp_millis(v)
                .map(|d| d.to_rfc3339())
                .ok_or_else(|| invalid("invalid time"))
        };
        let start = time(a)?;
        let end = time(b)?;
        let mut results = serde_json::Map::new();
        let mut errors = serde_json::Map::new();
        for id in &p.panel_ids {
            let result = self.run_one_panel(p, *id, &start, &end, policy).await;
            match result {
                Ok(v) => {
                    results.insert(id.to_string(), v);
                }
                Err(_) => {
                    errors.insert(
                        id.to_string(),
                        json!("panel query failed or is unsupported"),
                    );
                }
            }
        }
        if results.is_empty() {
            return Err(invalid("no panel queries could be executed"));
        }
        Ok(
            json!({"dashboardUid":p.dashboard_uid,"results":results,"errors":errors,"timeRange":{"start":start,"end":end}}),
        )
    }
    async fn run_one_panel(
        &self,
        p: &RunPanel,
        id: i64,
        start: &str,
        end: &str,
        policy: &crate::policy::Policy,
    ) -> Result<Value, HandError> {
        let targets = self
            .panel_queries(&PanelQueries {
                account_id: p.account_id.clone(),
                uid: p.dashboard_uid.clone(),
                panel_id: Some(id),
            })
            .await?;
        let row = targets
            .as_array()
            .and_then(|v| v.get(p.query_index.unwrap_or(0)))
            .ok_or_else(|| invalid("panel query not found"))?;
        let expr = row["query"]
            .as_str()
            .filter(|v| !v.trim().is_empty() && !v.contains('$'))
            .ok_or_else(|| invalid("unsupported or unresolved panel expression"))?;
        let ds = p
            .datasource_uid
            .as_deref()
            .or_else(|| row["datasource"]["uid"].as_str())
            .ok_or_else(|| invalid("datasource UID required"))?;
        let kind = row["datasource"]["type"]
            .as_str()
            .ok_or_else(|| invalid("datasource type required"))?;
        let data = match kind {
            "prometheus" if policy.allows_name("grafana_query_prometheus") => {
                let q:PrometheusQuery=serde_json::from_value(json!({"account_id":p.account_id,"datasourceUid":ds,"expr":expr,"queryType":"range","startTime":start,"endTime":end,"stepSeconds":60})).map_err(|_|HandError::Configuration)?;
                self.prometheus_query(&q).await?
            }
            "loki" if policy.allows_name("grafana_query_loki_logs") => {
                let q:LokiQuery=serde_json::from_value(json!({"account_id":p.account_id,"datasourceUid":ds,"logql":expr,"startRfc3339":start,"endRfc3339":end,"limit":100})).map_err(|_|HandError::Configuration)?;
                self.loki_query(&q).await?
            }
            _ => {
                return Err(invalid(
                    "only Prometheus and Loki panel queries are supported",
                ));
            }
        };
        Ok(
            json!({"panelId":id,"panelTitle":row["title"],"datasourceType":kind,"datasourceUid":ds,"query":expr,"results":data}),
        )
    }
}
