//! Read variants of the upstream Agent Observability MCP tools.
//! These routes are fixed to the selected Grafana origin's plugin proxy.
use crate::{
    cloud::range,
    grafana::{GrafanaApi, invalid},
    queries::parse_time,
};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp, http::ApiSegment};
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
fn encoded_time(value: i64, epoch: bool) -> Result<String, HandError> {
    if epoch {
        Ok((value / 1000).to_string())
    } else {
        fmt_time(value)
    }
}

fn saved_conversation_path<'a>(
    p: &'a AgentRead,
    q: &mut Vec<(&str, String)>,
) -> Result<Vec<&'a str>, HandError> {
    match p.operation.as_str() {
        "list_saved_conversations" => {
            push(q, "source", &p.source)?;
            Ok(vec!["eval", "saved-conversations"])
        }
        "get_saved_conversation" => Ok(vec!["eval", "saved-conversations", id(&p.saved_id)?]),
        "list_collections_for_saved_conversation" => Ok(vec![
            "eval",
            "saved-conversations",
            id(&p.saved_id)?,
            "collections",
        ]),
        _ => Err(unsupported_read()),
    }
}

fn experiment_tags(p: &AgentRead, q: &mut Vec<(&str, String)>) -> Result<(), HandError> {
    if p.tag.len() > 50 {
        return Err(invalid("too many tags"));
    }
    for tag in &p.tag {
        push(q, "tag", tag)?;
    }
    Ok(())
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
    for (key, time) in [(keys.0, a), (keys.1, b)] {
        if let Some(time) = time {
            q.push((key, encoded_time(time, epoch)?));
        }
    }
    Ok(())
}
fn unsupported_read() -> HandError {
    invalid("unsupported read operation for this Agent Observability tool")
}

fn conversations_path(p: &AgentRead) -> Result<Vec<&str>, HandError> {
    match p.operation.as_str() {
        "list" => Ok(vec!["query", "conversations"]),
        "get" => Ok(vec!["query", "conversations", id(&p.conversation_id)?]),
        _ => Err(unsupported_read()),
    }
}

fn generations_path(p: &AgentRead) -> Result<Vec<&str>, HandError> {
    match p.operation.as_str() {
        "get" => Ok(vec!["query", "generations", id(&p.generation_id)?]),
        "scores" => Ok(vec![
            "query",
            "generations",
            id(&p.generation_id)?,
            "scores",
        ]),
        _ => Err(unsupported_read()),
    }
}

fn list_agents<'a>(p: &AgentRead, q: &mut Vec<(&str, String)>) -> Result<Vec<&'a str>, HandError> {
    push(q, "name_prefix", &p.name_prefix)?;
    bounds(
        q,
        p.start_time.as_deref(),
        p.end_time.as_deref(),
        ("seen_after", "seen_before"),
        true,
    )?;
    Ok(vec!["query", "agents"])
}

fn agent_version(p: &AgentRead, q: &mut Vec<(&str, String)>) -> Result<(), HandError> {
    if p.version.is_empty() {
        return Ok(());
    }
    let hash = p
        .version
        .strip_prefix("sha256:")
        .ok_or_else(|| invalid("effective sha256 version required"))?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(invalid("invalid effective version"));
    }
    push(q, "version", &p.version)
}

fn agent_version_scores<'a>(
    p: &AgentRead,
    name: &str,
    q: &mut Vec<(&str, String)>,
) -> Result<Vec<&'a str>, HandError> {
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
    Ok(vec!["query", "agents", "version-scores"])
}

fn named_agent<'a>(p: &AgentRead, q: &mut Vec<(&str, String)>) -> Result<Vec<&'a str>, HandError> {
    let name = p
        .agent_name
        .as_deref()
        .ok_or_else(|| invalid("agent_name required"))?;
    if name.len() > 512 || (!p.version.is_empty() && p.operation != "get") {
        return Err(invalid("invalid agent name or version"));
    }
    q.push(("name", name.into()));
    match p.operation.as_str() {
        "get" => {
            agent_version(p, q)?;
            Ok(vec!["query", "agents", "lookup"])
        }
        "list_versions" => Ok(vec!["query", "agents", "versions"]),
        _ => agent_version_scores(p, name, q),
    }
}

fn agents_path<'a>(p: &AgentRead, q: &mut Vec<(&str, String)>) -> Result<Vec<&'a str>, HandError> {
    match p.operation.as_str() {
        "list" => list_agents(p, q),
        "get" | "list_versions" | "list_version_scores" => named_agent(p, q),
        _ => Err(unsupported_read()),
    }
}

fn evaluators_path<'a>(
    p: &'a AgentRead,
    q: &mut Vec<(&str, String)>,
) -> Result<Vec<&'a str>, HandError> {
    match p.operation.as_str() {
        "list_evaluators" => Ok(vec!["eval", "evaluators"]),
        "get_evaluator" => Ok(vec!["eval", "evaluators", id(&p.evaluator_id)?]),
        "list_templates" => {
            push(q, "scope", &p.scope)?;
            Ok(vec!["eval", "templates"])
        }
        "get_template" => Ok(vec!["eval", "templates", id(&p.template_id)?]),
        "list_template_versions" => Ok(vec!["eval", "templates", id(&p.template_id)?, "versions"]),
        "list_judge_providers" => Ok(vec!["eval", "judge", "providers"]),
        "list_judge_models" => {
            push(q, "provider", &p.provider)?;
            Ok(vec!["eval", "judge", "models"])
        }
        _ => Err(unsupported_read()),
    }
}

fn rules_path(p: &AgentRead) -> Result<Vec<&str>, HandError> {
    match p.operation.as_str() {
        "list_rules" => Ok(vec!["eval", "rules"]),
        "get_rule" => Ok(vec!["eval", "rules", id(&p.rule_id)?]),
        "list_guards" => Ok(vec!["eval", "hook-rules"]),
        "get_guard" => Ok(vec!["eval", "hook-rules", id(&p.rule_id)?]),
        _ => Err(unsupported_read()),
    }
}

fn collections_path<'a>(
    p: &'a AgentRead,
    q: &mut Vec<(&str, String)>,
) -> Result<Vec<&'a str>, HandError> {
    match p.operation.as_str() {
        "list_saved_conversations"
        | "get_saved_conversation"
        | "list_collections_for_saved_conversation" => saved_conversation_path(p, q),
        "list_collections" => Ok(vec!["eval", "collections"]),
        "get_collection" => Ok(vec!["eval", "collections", id(&p.collection_id)?]),
        "list_collection_members" => Ok(vec![
            "eval",
            "collections",
            id(&p.collection_id)?,
            "members",
        ]),
        _ => Err(unsupported_read()),
    }
}

fn experiment_list_filters(p: &AgentRead, q: &mut Vec<(&str, String)>) -> Result<(), HandError> {
    for (key, value) in [
        ("suite_id", &p.suite_id),
        ("status", &p.status),
        ("created_by", &p.created_by),
        ("order", &p.order),
    ] {
        push(q, key, value)?;
    }
    experiment_tags(p, q)?;
    bounds(
        q,
        p.completed_from.as_deref(),
        p.completed_to.as_deref(),
        ("completed_from", "completed_to"),
        false,
    )
}

fn experiment_listing<'a>(
    p: &AgentRead,
    q: &mut Vec<(&str, String)>,
) -> Result<Vec<&'a str>, HandError> {
    push(q, "source", &p.source)?;
    bounds(q, p.from.as_deref(), p.to.as_deref(), ("from", "to"), false)?;
    if p.operation == "list" {
        experiment_list_filters(p, q)?;
        Ok(vec!["eval", "experiments"])
    } else {
        Ok(vec!["eval", "experiment-facets"])
    }
}

fn experiments_path<'a>(
    p: &'a AgentRead,
    q: &mut Vec<(&str, String)>,
) -> Result<Vec<&'a str>, HandError> {
    match p.operation.as_str() {
        "list" | "list_facets" => experiment_listing(p, q),
        "get" => Ok(vec!["eval", "experiments", id(&p.experiment_id)?]),
        "get_report" => Ok(vec!["eval", "experiments", id(&p.experiment_id)?, "report"]),
        "list_trials" => Ok(vec!["eval", "experiments", id(&p.experiment_id)?, "trials"]),
        "list_scores" => Ok(vec!["eval", "experiments", id(&p.experiment_id)?, "scores"]),
        "get_trial" => Ok(vec!["eval", "test-case-trials", id(&p.trial_id)?]),
        "list_trial_scores" => Ok(vec!["eval", "test-case-trials", id(&p.trial_id)?, "scores"]),
        "list_trial_artifacts" => Ok(vec![
            "eval",
            "test-case-trials",
            id(&p.trial_id)?,
            "artifacts",
        ]),
        _ => Err(unsupported_read()),
    }
}

fn test_cases_path(p: &AgentRead) -> Result<Vec<&str>, HandError> {
    let mut path = vec![
        "eval",
        "test-suites",
        id(&p.suite_id)?,
        "versions",
        id(&p.version)?,
        "test-cases",
    ];
    if p.operation == "get_test_case" {
        path.push(id(&p.test_case_id)?);
    }
    Ok(path)
}

fn suites_path(p: &AgentRead) -> Result<Vec<&str>, HandError> {
    match p.operation.as_str() {
        "list_suites" => Ok(vec!["eval", "test-suites"]),
        "get_suite" => Ok(vec!["eval", "test-suites", id(&p.suite_id)?]),
        "list_test_cases" | "get_test_case" => test_cases_path(p),
        _ => Err(unsupported_read()),
    }
}

const AGENT_ROOT: [&str; 4] = ["api", "plugins", "grafana-agento11y-app", "resources"];

fn conversation_search_body(p: &AgentRead, limit: u32) -> Result<Value, HandError> {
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
    Ok(
        json!({"filters":p.filters,"time_range":{"from":fmt_time(a)?,"to":fmt_time(b)?},"page_size":limit,"cursor":p.cursor}),
    )
}

async fn search_conversations(c: &JsonHttp, p: &AgentRead, limit: u32) -> Result<Value, HandError> {
    let body = conversation_search_body(p, limit)?;
    let path = [AGENT_ROOT.as_slice(), &["query", "conversations", "search"]].concat();
    c.json(Method::POST, &path, &[], Some(&body)).await
}

type AgentRoute<'a> = (Vec<ApiSegment<'a>>, Vec<(&'static str, String)>);

fn read_route<'a>(p: &'a AgentRead, kind: &str, limit: u32) -> Result<AgentRoute<'a>, HandError> {
    let mut query = Vec::new();
    if p.operation.starts_with("list") || p.operation == "scores" {
        query.push(("limit", limit.to_string()));
        push(&mut query, "cursor", &p.cursor)?;
    }
    let parts = path(p, kind, &mut query)?;
    let segments = AGENT_ROOT
        .into_iter()
        .map(ApiSegment::Literal)
        .chain(parts.into_iter().map(ApiSegment::Opaque))
        .collect();
    Ok((segments, query))
}

fn truncate_report(p: &AgentRead, value: &mut Value) -> Result<(), HandError> {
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
    Ok(())
}

async fn read_agent_resource(
    c: &JsonHttp,
    p: &AgentRead,
    kind: &str,
    limit: u32,
) -> Result<Value, HandError> {
    let (segments, q) = read_route(p, kind, limit)?;
    let query = q.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>();
    let mut value = c
        .json_response(Method::GET, &segments, &query, None)
        .await?
        .body;
    if kind == "experiments" && p.operation == "get_report" {
        truncate_report(p, &mut value)?;
    }
    Ok(value)
}

fn path<'a>(
    p: &'a AgentRead,
    kind: &str,
    q: &mut Vec<(&str, String)>,
) -> Result<Vec<&'a str>, HandError> {
    match kind {
        "conversations" => conversations_path(p),
        "generations" => generations_path(p),
        "agents" => agents_path(p, q),
        "evaluators" => evaluators_path(p, q),
        "rules" => rules_path(p),
        "collections" => collections_path(p, q),
        "experiments" => experiments_path(p, q),
        "suites" => suites_path(p),
        _ => Err(unsupported_read()),
    }
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn agent_read(&self, p: &AgentRead, kind: &str) -> Result<Value, HandError> {
        let limit = p.limit.unwrap_or(50);
        if !(1..=500).contains(&limit) || p.cursor.len() > 8192 {
            return Err(invalid("invalid page limit or cursor"));
        }
        let c = self.client(&p.account_id).await?;
        if kind == "conversations" && p.operation == "search" {
            return search_conversations(&c, p, limit).await;
        }
        read_agent_resource(&c, p, kind, limit).await
    }
}

#[cfg(test)]
mod route_contracts {
    use super::*;

    fn request(operation: &str) -> AgentRead {
        serde_json::from_value(json!({"account_id": "fixture", "operation": operation}))
            .expect("valid Agent Observability request")
    }

    #[test]
    fn conversations_and_generations_require_scoped_identifiers() {
        let mut p = request("get");
        p.conversation_id = "conversation-id".into();
        p.generation_id = "generation-id".into();
        assert_eq!(
            path(&p, "conversations", &mut vec![]).unwrap(),
            vec!["query", "conversations", "conversation-id"]
        );
        assert_eq!(
            path(&p, "generations", &mut vec![]).unwrap(),
            vec!["query", "generations", "generation-id"]
        );
        p.conversation_id = "../cross-project".into();
        assert!(path(&p, "conversations", &mut vec![]).is_err());
    }

    #[test]
    fn agent_version_lookup_preserves_explicit_hash_and_name() {
        let mut p = request("get");
        p.agent_name = Some("selected-agent".into());
        p.version = format!("sha256:{}", "a".repeat(64));
        let mut q = Vec::new();
        assert_eq!(
            path(&p, "agents", &mut q).unwrap(),
            vec!["query", "agents", "lookup"]
        );
        assert_eq!(q[0], ("name", "selected-agent".into()));
        assert_eq!(q[1], ("version", p.version.clone()));
        p.version = "sha256:INVALID".into();
        assert!(path(&p, "agents", &mut vec![]).is_err());
    }

    #[test]
    fn version_scores_require_named_agent_and_absolute_bounds() {
        let mut p = request("list_version_scores");
        p.agent_name = Some(String::new());
        assert!(path(&p, "agents", &mut vec![]).is_err());
        p.agent_name = Some("worker".into());
        p.start_time = Some("2026-01-01T00:00:00Z".into());
        p.end_time = Some("2026-01-02T00:00:00Z".into());
        let mut q = Vec::new();
        assert_eq!(
            path(&p, "agents", &mut q).unwrap(),
            vec!["query", "agents", "version-scores"]
        );
        assert_eq!(q[0], ("name", "worker".into()));
        assert!(q.iter().any(|(key, _)| *key == "from"));
    }

    #[test]
    fn experiment_routes_preserve_filters_and_tag_bounds() {
        let mut p = request("list");
        p.source = "traces".into();
        p.tag = vec!["first".into(), "second".into()];
        let mut q = Vec::new();
        assert_eq!(
            path(&p, "experiments", &mut q).unwrap(),
            vec!["eval", "experiments"]
        );
        assert_eq!(
            q,
            vec![
                ("source", "traces".into()),
                ("tag", "first".into()),
                ("tag", "second".into())
            ]
        );
        p.tag = vec!["tag".into(); 51];
        assert!(path(&p, "experiments", &mut vec![]).is_err());
    }

    #[test]
    fn evaluator_and_collection_routes_remain_scoped() {
        let mut p = request("get_evaluator");
        p.evaluator_id = "evaluator".into();
        assert_eq!(
            path(&p, "evaluators", &mut vec![]).unwrap(),
            vec!["eval", "evaluators", "evaluator"]
        );
        p.operation = "get_collection".into();
        p.collection_id = "collection".into();
        assert_eq!(
            path(&p, "collections", &mut vec![]).unwrap(),
            vec!["eval", "collections", "collection"]
        );
    }

    #[test]
    fn suite_routes_preserve_version_and_case_identity() {
        let mut p = request("get_test_case");
        p.suite_id = "suite".into();
        p.version = "v2".into();
        p.test_case_id = "case".into();
        assert_eq!(
            path(&p, "suites", &mut vec![]).unwrap(),
            vec![
                "eval",
                "test-suites",
                "suite",
                "versions",
                "v2",
                "test-cases",
                "case"
            ]
        );
    }

    #[test]
    fn search_cursor_is_bound_to_absolute_time_range() {
        let mut p = request("search");
        p.cursor = "opaque-cursor".into();
        assert!(conversation_search_body(&p, 50).is_err());
        p.start_time = Some("2026-01-01T00:00:00Z".into());
        p.end_time = Some("2026-01-02T00:00:00Z".into());
        let body = conversation_search_body(&p, 50).unwrap();
        assert_eq!(body["cursor"], "opaque-cursor");
        assert_eq!(body["page_size"], 50);
        assert!(body["time_range"]["from"].is_string());
    }

    #[test]
    fn report_projection_truncates_rows_and_preserves_counts() {
        let mut p = request("get_report");
        p.row_limit = Some(2);
        let mut value = json!({"rows": [1,2,3], "other": "retained"});
        truncate_report(&p, &mut value).unwrap();
        assert_eq!(value["rows"], json!([1, 2]));
        assert_eq!(value["total_row_count"], 3);
        assert_eq!(value["rows_truncated"], json!(true));
        p.row_limit = Some(501);
        assert!(truncate_report(&p, &mut value).is_err());
    }
}
