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
fn validate_alloy_labels(input: &Alloy) -> Result<(), HandError> {
    if input.approved_labels.is_empty()
        || input.approved_labels.len() + input.required_labels.len() > 100
        || input
            .approved_labels
            .iter()
            .chain(&input.required_labels)
            .any(|label| !identifier(label))
    {
        return Err(invalid(
            "valid approved and required label names are required",
        ));
    }
    Ok(())
}

fn alloy_target(input: &Alloy) -> Result<(String, String), HandError> {
    let name = input.component_name.as_deref().unwrap_or("enforce_labels");
    let forward = input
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
    Ok((name.to_owned(), forward.to_owned()))
}

fn selected_panel_query(input: &RunPanel, targets: &Value) -> Result<Value, HandError> {
    targets
        .as_array()
        .and_then(|rows| rows.get(input.query_index.unwrap_or(0)))
        .cloned()
        .ok_or_else(|| invalid("panel query not found"))
}

fn panel_query_source(
    input: &RunPanel,
    row: &Value,
) -> Result<(String, String, String), HandError> {
    let expression = row["query"]
        .as_str()
        .filter(|value| !value.trim().is_empty() && !value.contains('$'))
        .ok_or_else(|| invalid("unsupported or unresolved panel expression"))?;
    let datasource = input
        .datasource_uid
        .as_deref()
        .or_else(|| row["datasource"]["uid"].as_str())
        .ok_or_else(|| invalid("datasource UID required"))?;
    let kind = row["datasource"]["type"]
        .as_str()
        .ok_or_else(|| invalid("datasource type required"))?;
    Ok((
        expression.to_owned(),
        datasource.to_owned(),
        kind.to_owned(),
    ))
}

fn validate_alloy_inputs(input: &Alloy) -> Result<(String, String), HandError> {
    validate_alloy_labels(input)?;
    alloy_target(input)
}

fn append_level_normalization(output: &mut String) {
    for (regex, normalized) in [
        ("^(?i)I(nfo)?$", "info"),
        ("^(?i)W(arn(ing)?)?$", "warn"),
        ("^(?i)E(rr(or)?)?$", "error"),
        ("^(?i)D(ebug)?$", "debug"),
    ] {
        output.push_str(&format!(
            "  stage.replace {{\n    source = \"level\"\n    expression = {}\n    replace = {}\n  }}\n",
            json!(regex), json!(normalized),
        ));
    }
    output.push_str("  stage.labels {\n    values = { level = \"\" }\n  }\n");
}

fn append_required_labels(output: &mut String, labels: &[String]) {
    for label in labels {
        output.push_str(&format!(
            "  stage.template {{\n    source = {}\n    template = \"{{{{ if .Value }}}}{{{{ .Value }}}}{{{{ else }}}}unknown{{{{ end }}}}\"\n  }}\n  stage.labels {{\n    values = {{ {} = \"\" }}\n  }}\n",
            json!(label), label,
        ));
    }
}

fn approved_label_set(input: &Alloy) -> BTreeSet<&str> {
    input
        .approved_labels
        .iter()
        .chain(&input.required_labels)
        .map(String::as_str)
        .collect()
}

const ASSERTIONS_ROUTE: &[&str] = &[
    "api",
    "plugins",
    "grafana-asserts-app",
    "resources",
    "asserts",
    "api-server",
    "v1",
    "assertions",
    "llm-summary",
];
fn render_alloy(input: &Alloy, name: &str, forward: &str) -> String {
    let mut output = format!(
        "loki.process {} {{\n  forward_to = [{}]\n",
        json!(name),
        forward
    );
    if input.normalize_log_level {
        append_level_normalization(&mut output);
    }
    append_required_labels(&mut output, &input.required_labels);
    output.push_str(&format!(
        "  stage.label_keep {{\n    values = {}\n  }}\n}}\n",
        json!(approved_label_set(input)),
    ));
    output
}

fn alloy(input: &Alloy) -> Result<Value, HandError> {
    let (name, forward) = validate_alloy_inputs(input)?;
    Ok(json!({
        "alloy": render_alloy(input, &name, &forward),
        "notes": ["Only approved and required labels are kept; review the snippet before applying it."],
    }))
}
fn validate_assertion_entity(input: &Assertions) -> Result<(), HandError> {
    if input.entity_type.trim().is_empty()
        || input.entity_name.trim().is_empty()
        || input.entity_type.len() > 512
        || input.entity_name.len() > 512
    {
        return Err(invalid("entity type and name required"));
    }
    Ok(())
}

fn assertion_scope(input: &Assertions) -> serde_json::Map<String, Value> {
    [
        ("env", &input.env),
        ("site", &input.site),
        ("namespace", &input.namespace),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.as_ref().map(|value| (key.to_owned(), json!(value))))
    .collect()
}

fn assertion_payload(input: &Assertions) -> Result<Value, HandError> {
    validate_assertion_entity(input)?;
    let (start, end) = range(Some(&input.start_time), Some(&input.end_time))?;
    Ok(json!({
        "startTime":start, "endTime":end,
        "entityKeys":[{
            "name":input.entity_name, "type":input.entity_type,
            "scope":assertion_scope(input),
        }],
        "suggestionSrcEntities":[],
        "alertCategories":["saturation","amend","anomaly","failure","error"],
    }))
}

struct PanelRunContext<'a> {
    input: &'a RunPanel,
    start: String,
    end: String,
    policy: &'a crate::policy::Policy,
}

struct PanelQueryPlan {
    id: i64,
    row: Value,
    expression: String,
    datasource: String,
    kind: String,
}

fn validate_run_panel(input: &RunPanel) -> Result<(), HandError> {
    if input.panel_ids.is_empty()
        || input.panel_ids.len() > 10
        || input.panel_ids.iter().any(|id| *id < 0)
        || input.panel_ids.iter().collect::<BTreeSet<_>>().len() != input.panel_ids.len()
        || !input.variables.is_empty()
        || input.datasource_type.is_some()
    {
        return Err(invalid(
            "1..10 unique panel IDs required; variable interpolation and type fallback are not supported",
        ));
    }
    Ok(())
}

fn panel_time_window(input: &RunPanel) -> Result<(String, String), HandError> {
    let (start, end) = range(input.start.as_deref(), input.end.as_deref())?;
    let format = |value| {
        chrono::DateTime::from_timestamp_millis(value)
            .map(|date| date.to_rfc3339())
            .ok_or_else(|| invalid("invalid time"))
    };
    Ok((format(start)?, format(end)?))
}

fn panel_query_plan(
    input: &RunPanel,
    id: i64,
    targets: &Value,
) -> Result<PanelQueryPlan, HandError> {
    let row = selected_panel_query(input, targets)?;
    let (expression, datasource, kind) = panel_query_source(input, &row)?;
    Ok(PanelQueryPlan {
        id,
        row,
        expression,
        datasource,
        kind,
    })
}

fn panel_result(plan: &PanelQueryPlan, data: Value) -> Value {
    json!({
        "panelId":plan.id, "panelTitle":plan.row["title"],
        "datasourceType":plan.kind, "datasourceUid":plan.datasource,
        "query":plan.expression, "results":data,
    })
}

fn panel_prometheus_input(
    context: &PanelRunContext<'_>,
    plan: &PanelQueryPlan,
) -> Result<PrometheusQuery, HandError> {
    serde_json::from_value(json!({
        "account_id":context.input.account_id, "datasourceUid":plan.datasource,
        "expr":plan.expression, "queryType":"range",
        "startTime":context.start, "endTime":context.end, "stepSeconds":60,
    }))
    .map_err(|_| HandError::Configuration)
}

fn panel_loki_input(
    context: &PanelRunContext<'_>,
    plan: &PanelQueryPlan,
) -> Result<LokiQuery, HandError> {
    serde_json::from_value(json!({
        "account_id":context.input.account_id, "datasourceUid":plan.datasource,
        "logql":plan.expression, "startRfc3339":context.start,
        "endRfc3339":context.end, "limit":100,
    }))
    .map_err(|_| HandError::Configuration)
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
    pub async fn assertions(&self, input: &Assertions) -> Result<Value, HandError> {
        let payload = assertion_payload(input)?;
        self.client(&input.account_id)
            .await?
            .json(Method::POST, ASSERTIONS_ROUTE, &[], Some(&payload))
            .await
    }

    async fn execute_prometheus_panel(
        &self,
        context: &PanelRunContext<'_>,
        plan: &PanelQueryPlan,
    ) -> Result<Value, HandError> {
        let input = panel_prometheus_input(context, plan)?;
        self.prometheus_query(&input).await
    }

    async fn execute_loki_panel(
        &self,
        context: &PanelRunContext<'_>,
        plan: &PanelQueryPlan,
    ) -> Result<Value, HandError> {
        let input = panel_loki_input(context, plan)?;
        self.loki_query(&input).await
    }

    async fn execute_panel_source(
        &self,
        context: &PanelRunContext<'_>,
        plan: &PanelQueryPlan,
    ) -> Result<Value, HandError> {
        match plan.kind.as_str() {
            "prometheus" if context.policy.allows_name("grafana_query_prometheus") => {
                self.execute_prometheus_panel(context, plan).await
            }
            "loki" if context.policy.allows_name("grafana_query_loki_logs") => {
                self.execute_loki_panel(context, plan).await
            }
            _ => Err(invalid(
                "only Prometheus and Loki panel queries are supported",
            )),
        }
    }

    async fn run_one_panel(
        &self,
        context: &PanelRunContext<'_>,
        id: i64,
    ) -> Result<Value, HandError> {
        let targets = self
            .panel_queries(&PanelQueries {
                account_id: context.input.account_id.clone(),
                uid: context.input.dashboard_uid.clone(),
                panel_id: Some(id),
            })
            .await?;
        let plan = panel_query_plan(context.input, id, &targets)?;
        let data = self.execute_panel_source(context, &plan).await?;
        Ok(panel_result(&plan, data))
    }

    async fn collect_panel_results(
        &self,
        context: &PanelRunContext<'_>,
    ) -> (
        serde_json::Map<String, Value>,
        serde_json::Map<String, Value>,
    ) {
        let mut results = serde_json::Map::new();
        let mut errors = serde_json::Map::new();
        for id in &context.input.panel_ids {
            match self.run_one_panel(context, *id).await {
                Ok(value) => {
                    results.insert(id.to_string(), value);
                }
                Err(_) => {
                    errors.insert(
                        id.to_string(),
                        json!("panel query failed or is unsupported"),
                    );
                }
            }
        }
        (results, errors)
    }

    pub async fn run_panel(
        &self,
        input: &RunPanel,
        policy: &crate::policy::Policy,
    ) -> Result<Value, HandError> {
        validate_run_panel(input)?;
        let (start, end) = panel_time_window(input)?;
        let context = PanelRunContext {
            input,
            start,
            end,
            policy,
        };
        let (results, errors) = self.collect_panel_results(&context).await;
        if results.is_empty() {
            return Err(invalid("no panel queries could be executed"));
        }
        Ok(json!({
            "dashboardUid":input.dashboard_uid, "results":results, "errors":errors,
            "timeRange":{"start":context.start,"end":context.end},
        }))
    }
}
