//! Read variants of the upstream Agent Observability MCP tools.
//! These routes are fixed to the selected Grafana origin's plugin proxy.
use crate::{
    cloud::range,
    grafana::{GrafanaApi, invalid},
    queries::parse_time,
};
use briareus_hand_core::{AccountDirectory, HandError, http::ApiSegment};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentRead {
    pub account_id: String,
    pub operation: String,
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursor: String,
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub generation_id: String,
    pub agent_name: Option<String>,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub name_prefix: String,
    #[serde(default)]
    pub filters: String,
    pub start_time: Option<String>,
    pub end_time: Option<String>,
    #[serde(default)]
    pub evaluator_id: String,
    #[serde(default)]
    pub template_id: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub rule_id: String,
    #[serde(default)]
    pub saved_id: String,
    #[serde(default)]
    pub collection_id: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub experiment_id: String,
    #[serde(default)]
    pub trial_id: String,
    #[serde(default)]
    pub suite_id: String,
    #[serde(default)]
    pub test_case_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub created_by: String,
    #[serde(default)]
    pub order: String,
    #[serde(default)]
    pub tag: Vec<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub completed_from: Option<String>,
    pub completed_to: Option<String>,
    pub row_limit: Option<u32>,
}
fn id(s: &str) -> Result<&str, HandError> {
    if s.trim().is_empty()
        || s.len() > 512
        || s.contains(['/', '\\'])
        || matches!(s, "." | "..")
        || s.chars().any(char::is_control)
    {
        return Err(invalid("invalid Agent Observability identifier"));
    }
    Ok(s)
}
fn push<'a>(q: &mut Vec<(&'a str, String)>, k: &'a str, v: &str) -> Result<(), HandError> {
    if v.len() > 8192 {
        return Err(invalid("filter too long"));
    }
    if !v.is_empty() {
        q.push((k, v.to_owned()));
    }
    Ok(())
}
fn fmt_time(ms: i64) -> Result<String, HandError> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339())
        .ok_or_else(|| invalid("invalid timestamp"))
}
fn bounds(
    q: &mut Vec<(&str, String)>,
    a: Option<&str>,
    b: Option<&str>,
    keys: (&'static str, &'static str),
    epoch: bool,
) -> Result<(), HandError> {
    let now = chrono::Utc::now().timestamp_millis();
    let a = a.map(|s| parse_time(s, now)).transpose()?;
    let b = b.map(|s| parse_time(s, now)).transpose()?;
    if a.zip(b).is_some_and(|(a, b)| a > b) {
        return Err(invalid("invalid time window"));
    }
    for (key, t) in [(keys.0, a), (keys.1, b)] {
        if let Some(t) = t {
            q.push((
                key,
                if epoch {
                    (t / 1000).to_string()
                } else {
                    fmt_time(t)?
                },
            ));
        }
    }
    Ok(())
}
fn path<'a>(
    p: &'a AgentRead,
    kind: &str,
    q: &mut Vec<(&str, String)>,
) -> Result<Vec<&'a str>, HandError> {
    let op = p.operation.as_str();
    let r = match (kind, op) {
        ("conversations", "list") => vec!["query", "conversations"],
        ("conversations", "get") => vec!["query", "conversations", id(&p.conversation_id)?],
        ("generations", "get") => vec!["query", "generations", id(&p.generation_id)?],
        ("generations", "scores") => vec!["query", "generations", id(&p.generation_id)?, "scores"],
        ("agents", "list") => {
            push(q, "name_prefix", &p.name_prefix)?;
            bounds(
                q,
                p.start_time.as_deref(),
                p.end_time.as_deref(),
                ("seen_after", "seen_before"),
                true,
            )?;
            vec!["query", "agents"]
        }
        ("agents", "get" | "list_versions" | "list_version_scores") => {
            let name = p
                .agent_name
                .as_deref()
                .ok_or_else(|| invalid("agent_name required"))?;
            if name.len() > 512 || (!p.version.is_empty() && op != "get") {
                return Err(invalid("invalid agent name or version"));
            }
            q.push(("name", name.into()));
            match op {
                "get" => {
                    if !p.version.is_empty() {
                        let h = p
                            .version
                            .strip_prefix("sha256:")
                            .ok_or_else(|| invalid("effective sha256 version required"))?;
                        if h.len() != 64
                            || !h
                                .bytes()
                                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                        {
                            return Err(invalid("invalid effective version"));
                        }
                        push(q, "version", &p.version)?;
                    }
                    vec!["query", "agents", "lookup"]
                }
                "list_versions" => vec!["query", "agents", "versions"],
                _ => {
                    if name.is_empty() {
                        return Err(invalid("version scores require named agent"));
                    }
                    bounds(
                        q,
                        p.start_time.as_deref(),
                        p.end_time.as_deref(),
                        ("from", "to"),
                        false,
                    )?;
                    vec!["query", "agents", "version-scores"]
                }
            }
        }
        ("evaluators", "list_evaluators") => vec!["eval", "evaluators"],
        ("evaluators", "get_evaluator") => vec!["eval", "evaluators", id(&p.evaluator_id)?],
        ("evaluators", "list_templates") => {
            push(q, "scope", &p.scope)?;
            vec!["eval", "templates"]
        }
        ("evaluators", "get_template") => vec!["eval", "templates", id(&p.template_id)?],
        ("evaluators", "list_template_versions") => {
            vec!["eval", "templates", id(&p.template_id)?, "versions"]
        }
        ("evaluators", "list_judge_providers") => vec!["eval", "judge", "providers"],
        ("evaluators", "list_judge_models") => {
            push(q, "provider", &p.provider)?;
            vec!["eval", "judge", "models"]
        }
        ("rules", "list_rules") => vec!["eval", "rules"],
        ("rules", "get_rule") => vec!["eval", "rules", id(&p.rule_id)?],
        ("rules", "list_guards") => vec!["eval", "hook-rules"],
        ("rules", "get_guard") => vec!["eval", "hook-rules", id(&p.rule_id)?],
        ("collections", "list_saved_conversations") => {
            push(q, "source", &p.source)?;
            vec!["eval", "saved-conversations"]
        }
        ("collections", "get_saved_conversation") => {
            vec!["eval", "saved-conversations", id(&p.saved_id)?]
        }
        ("collections", "list_collections_for_saved_conversation") => vec![
            "eval",
            "saved-conversations",
            id(&p.saved_id)?,
            "collections",
        ],
        ("collections", "list_collections") => vec!["eval", "collections"],
        ("collections", "get_collection") => vec!["eval", "collections", id(&p.collection_id)?],
        ("collections", "list_collection_members") => {
            vec!["eval", "collections", id(&p.collection_id)?, "members"]
        }
        ("experiments", "list" | "list_facets") => {
            push(q, "source", &p.source)?;
            bounds(q, p.from.as_deref(), p.to.as_deref(), ("from", "to"), false)?;
            if op == "list" {
                for (k, v) in [
                    ("suite_id", &p.suite_id),
                    ("status", &p.status),
                    ("created_by", &p.created_by),
                    ("order", &p.order),
                ] {
                    push(q, k, v)?;
                }
                if p.tag.len() > 50 {
                    return Err(invalid("too many tags"));
                }
                for t in &p.tag {
                    push(q, "tag", t)?;
                }
                bounds(
                    q,
                    p.completed_from.as_deref(),
                    p.completed_to.as_deref(),
                    ("completed_from", "completed_to"),
                    false,
                )?;
                vec!["eval", "experiments"]
            } else {
                vec!["eval", "experiment-facets"]
            }
        }
        ("experiments", "get") => vec!["eval", "experiments", id(&p.experiment_id)?],
        ("experiments", "get_report") => {
            vec!["eval", "experiments", id(&p.experiment_id)?, "report"]
        }
        ("experiments", "list_trials") => {
            vec!["eval", "experiments", id(&p.experiment_id)?, "trials"]
        }
        ("experiments", "list_scores") => {
            vec!["eval", "experiments", id(&p.experiment_id)?, "scores"]
        }
        ("experiments", "get_trial") => vec!["eval", "test-case-trials", id(&p.trial_id)?],
        ("experiments", "list_trial_scores") => {
            vec!["eval", "test-case-trials", id(&p.trial_id)?, "scores"]
        }
        ("experiments", "list_trial_artifacts") => {
            vec!["eval", "test-case-trials", id(&p.trial_id)?, "artifacts"]
        }
        ("suites", "list_suites") => vec!["eval", "test-suites"],
        ("suites", "get_suite") => vec!["eval", "test-suites", id(&p.suite_id)?],
        ("suites", "list_test_cases" | "get_test_case") => {
            let mut r = vec![
                "eval",
                "test-suites",
                id(&p.suite_id)?,
                "versions",
                id(&p.version)?,
                "test-cases",
            ];
            if op == "get_test_case" {
                r.push(id(&p.test_case_id)?);
            }
            r
        }
        _ => {
            return Err(invalid(
                "unsupported read operation for this Agent Observability tool",
            ));
        }
    };
    Ok(r)
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn agent_read(&self, p: &AgentRead, kind: &str) -> Result<Value, HandError> {
        let limit = p.limit.unwrap_or(50);
        if !(1..=500).contains(&limit) || p.cursor.len() > 8192 {
            return Err(invalid("invalid page limit or cursor"));
        }
        let c = self.client(&p.account_id).await?;
        let root = ["api", "plugins", "grafana-agento11y-app", "resources"];
        if kind == "conversations" && p.operation == "search" {
            if p.filters.len() > 8192 {
                return Err(invalid("filter too long"));
            }
            if !p.cursor.is_empty()
                && [p.start_time.as_deref(), p.end_time.as_deref()]
                    .iter()
                    .any(|t| t.is_none_or(|s| chrono::DateTime::parse_from_rfc3339(s).is_err()))
            {
                return Err(invalid("cursor requires identical absolute RFC3339 bounds"));
            }
            let (a, b) = range(
                p.start_time.as_deref().or(Some("now-24h")),
                p.end_time.as_deref(),
            )?;
            let body = json!({"filters":p.filters,"time_range":{"from":fmt_time(a)?,"to":fmt_time(b)?},"page_size":limit,"cursor":p.cursor});
            let path = [root.as_slice(), &["query", "conversations", "search"]].concat();
            return c.json(Method::POST, &path, &[], Some(&body)).await;
        }
        let mut q = Vec::new();
        if p.operation.starts_with("list") || p.operation == "scores" {
            q.push(("limit", limit.to_string()));
            push(&mut q, "cursor", &p.cursor)?;
        }
        let parts = path(p, kind, &mut q)?;
        let segments = root
            .iter()
            .copied()
            .map(ApiSegment::Literal)
            .chain(parts.into_iter().map(ApiSegment::Opaque))
            .collect::<Vec<_>>();
        let query = q.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>();
        let mut value = c
            .json_response(Method::GET, &segments, &query, None)
            .await?
            .body;
        if kind == "experiments" && p.operation == "get_report" {
            let n = p.row_limit.unwrap_or(50);
            if !(1..=500).contains(&n) {
                return Err(invalid("invalid report row limit"));
            }
            if let Some(rows) = value["rows"].as_array_mut() {
                let total = rows.len();
                rows.truncate(n as usize);
                value["total_row_count"] = json!(total);
                value["rows_truncated"] = json!(total > n as usize);
            }
        }
        Ok(value)
    }
}
