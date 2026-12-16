//! Native adaptation of upstream alerting_manage_rules, routing and silences.
use crate::grafana::{GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp, http::ApiSegment};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const PROVISION: &[&str] = &["api", "v1", "provisioning"];
const SILENCES: &[&str] = &["api", "alertmanager", "grafana", "api", "v2"];
fn route<'a>(base: &[&'a str], tail: &[&'a str]) -> Vec<&'a str> {
    [base, tail].concat()
}
fn cap() -> usize {
    200
}
fn hundred() -> usize {
    100
}
fn yes() -> bool {
    true
}
fn managed() -> String {
    "grafana".into()
}
fn selected(value: Option<&str>) -> Result<&str, HandError> {
    let s = value.ok_or_else(|| invalid("resource identifier is required"))?;
    uid(s)?;
    Ok(s)
}
fn project(v: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| v.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}
fn object(v: &Value) -> Result<(), HandError> {
    if !v.is_object() || v.to_string().len() > 1024 * 1024 {
        return Err(invalid("expected JSON object <= 1 MiB"));
    }
    Ok(())
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RulesRead {
    pub account_id: String,
    pub operation: String,
    pub rule_uid: Option<String>,
    pub datasource_uid: Option<String>,
    #[serde(default)]
    pub folder_uid: String,
    #[serde(default)]
    pub rule_group: String,
    #[serde(default)]
    pub search_rule_name: String,
    #[serde(default)]
    pub search_folder: String,
    #[serde(default)]
    pub rule_type: String,
    #[serde(default)]
    pub states: Vec<String>,
    #[serde(default = "cap")]
    pub rule_limit: usize,
    #[serde(default)]
    pub limit_alerts: usize,
    #[serde(default)]
    pub cursor: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RulesWrite {
    pub account_id: String,
    pub operation: String,
    pub rule_uid: Option<String>,
    pub interval_seconds: Option<u64>,
    pub expected_group: Option<Value>,
    #[serde(default = "managed")]
    pub managed_by: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub rule_group: String,
    #[serde(default)]
    pub folder_uid: String,
    #[serde(default)]
    pub condition: String,
    #[serde(default)]
    pub data: Vec<Value>,
    #[serde(default)]
    pub no_data_state: String,
    #[serde(default)]
    pub exec_err_state: String,
    #[serde(default, rename = "for")]
    pub duration: String,
    pub keep_firing_for: Option<String>,
    #[serde(default)]
    pub is_paused: bool,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub org_id: Option<u64>,
    pub notification_settings: Option<Value>,
    pub record: Option<Value>,
    pub missing_series_evals_to_resolve: Option<u64>,
    #[serde(default = "yes")]
    pub disable_provenance: bool,
    #[serde(default)]
    pub confirm: bool,
}
fn validate_rule_fields(p: &RulesWrite) -> Result<(), HandError> {
    uid(&p.folder_uid)?;
    if p.title.trim().is_empty()
        || p.rule_group.trim().is_empty()
        || p.title.len() > 256
        || p.rule_group.len() > 256
        || p.data.is_empty()
        || p.data.len() > 26
        || p.duration.is_empty()
        || p.duration.len() > 64
        || p.org_id.unwrap_or(0) == 0
    {
        return Err(invalid(
            "title, rule_group, folder_uid, org_id, for and 1..26 queries are required",
        ));
    }
    Ok(())
}

fn canonical_rule_state(value: &str, options: &[&str]) -> Result<String, HandError> {
    options
        .iter()
        .find(|state| state.eq_ignore_ascii_case(value))
        .map(|state| state.to_string())
        .ok_or_else(|| invalid("invalid alert rule state"))
}

fn rule_query_reference(
    query: &mut Value,
    index: usize,
    refs: &mut BTreeSet<String>,
) -> Result<(), HandError> {
    let reference = query["refId"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| ((b'A' + index as u8) as char).to_string());
    uid(&reference)?;
    if !refs.insert(reference.clone()) {
        return Err(invalid("duplicate query refId"));
    }
    query["refId"] = json!(reference);
    query["model"]["refId"] = json!(reference);
    Ok(())
}

fn rule_query_window(query: &mut Value, datasource: &str) -> Result<(), HandError> {
    if query.get("relativeTimeRange").is_none() {
        query["relativeTimeRange"] = if datasource == "__expr__" {
            json!({"from":0,"to":0})
        } else {
            json!({"from":600,"to":0})
        };
    }
    let from = query["relativeTimeRange"]["from"]
        .as_u64()
        .ok_or_else(|| invalid("invalid relativeTimeRange"))?;
    let to = query["relativeTimeRange"]["to"]
        .as_u64()
        .ok_or_else(|| invalid("invalid relativeTimeRange"))?;
    if from < to || from > 31 * 86400 {
        return Err(invalid("invalid relativeTimeRange"));
    }
    Ok(())
}

fn normalized_rule_query(
    value: &Value,
    index: usize,
    refs: &mut BTreeSet<String>,
) -> Result<Value, HandError> {
    object(value)?;
    let mut query = value.clone();
    let ds = query["datasourceUid"]
        .as_str()
        .ok_or_else(|| invalid("query datasourceUid required"))?
        .to_owned();
    uid(&ds)?;
    object(&query["model"])?;
    rule_query_reference(&mut query, index, refs)?;
    rule_query_window(&mut query, &ds)?;
    Ok(query)
}

fn validated_rule_queries(p: &RulesWrite) -> Result<Vec<Value>, HandError> {
    let mut refs = BTreeSet::new();
    let queries = p
        .data
        .iter()
        .enumerate()
        .map(|(index, query)| normalized_rule_query(query, index, &mut refs))
        .collect::<Result<Vec<_>, _>>()?;
    if !refs.contains(&p.condition) {
        return Err(invalid("condition must reference an alert query"));
    }
    Ok(queries)
}

fn optional_rule_objects(p: &RulesWrite, body: &mut Value) -> Result<(), HandError> {
    for (key, value) in [
        ("notification_settings", &p.notification_settings),
        ("record", &p.record),
    ] {
        if let Some(value) = value {
            object(value)?;
            body[key] = value.clone();
        }
    }
    Ok(())
}

fn optional_rule_fields(p: &RulesWrite, body: &mut Value) -> Result<(), HandError> {
    if let Some(id) = &p.rule_uid {
        uid(id)?;
        body["uid"] = json!(id);
    }
    optional_rule_objects(p, body)?;
    if let Some(v) = &p.keep_firing_for {
        body["keepFiringFor"] = json!(v);
    }
    if let Some(v) = p.missing_series_evals_to_resolve {
        body["missingSeriesEvalsToResolve"] = json!(v);
    }
    Ok(())
}

fn rule_body(p: &RulesWrite) -> Result<Value, HandError> {
    validate_rule_fields(p)?;
    let no_data = canonical_rule_state(&p.no_data_state, &["Alerting", "NoData", "OK"])?;
    let exec_err = canonical_rule_state(&p.exec_err_state, &["Alerting", "Error", "OK"])?;
    let queries = validated_rule_queries(p)?;
    let mut body = json!({"title":p.title,"ruleGroup":p.rule_group,"folderUID":p.folder_uid,"condition":p.condition,"data":queries,"noDataState":no_data,"execErrState":exec_err,"for":p.duration,"isPaused":p.is_paused,"annotations":p.annotations,"labels":p.labels,"orgID":p.org_id});
    optional_rule_fields(p, &mut body)?;
    object(&body)?;
    Ok(body)
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingRead {
    pub account_id: String,
    pub operation: String,
    pub datasource_uid: Option<String>,
    pub name: Option<String>,
    pub contact_point_title: Option<String>,
    pub time_interval_name: Option<String>,
    /// Grafana 13 receiver UID, distinct from the user-visible contact-point title.
    pub receiver_uid: Option<String>,
    pub namespace: Option<String>,
    #[serde(default = "hundred")]
    pub limit: usize,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoutingWrite {
    pub account_id: String,
    pub operation: String,
    #[serde(default = "managed")]
    pub managed_by: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub settings: Value,
    pub policy: Option<Value>,
    pub expected_policy: Option<Value>,
    pub interval: Option<Value>,
    pub uid: Option<String>,
    #[serde(default)]
    pub disable_resolve_message: bool,
    #[serde(default = "yes")]
    pub disable_provenance: bool,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct SilenceMatcher {
    name: String,
    value: String,
    #[serde(default, rename = "isRegex")]
    regex: bool,
    #[serde(default = "yes", rename = "isEqual")]
    equal: bool,
}
impl SilenceMatcher {
    fn validate(&self) -> Result<(), HandError> {
        if self.name.is_empty()
            || self.name.len() > 128
            || !self
                .name
                .bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
            || self.value.len() > 1024
        {
            return Err(invalid("invalid silence label matcher"));
        }
        Ok(())
    }
    fn filter(&self) -> Result<String, HandError> {
        self.validate()?;
        let op = match (self.regex, self.equal) {
            (true, true) => "=~",
            (true, false) => "!~",
            (false, true) => "=",
            (false, false) => "!=",
        };
        Ok(format!("{}{}{}", self.name, op, json!(self.value)))
    }
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SilencesRead {
    pub account_id: String,
    pub operation: String,
    pub silence_id: Option<String>,
    pub rule_uid: Option<String>,
    #[serde(default)]
    pub matchers: Vec<SilenceMatcher>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SilencesWrite {
    pub account_id: String,
    pub operation: String,
    pub silence_id: Option<String>,
    #[serde(default)]
    pub matchers: Vec<SilenceMatcher>,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub comment: Option<String>,
    pub created_by: Option<String>,
    #[serde(default)]
    pub confirm: bool,
}
fn validate_silence_matchers(matchers: &[SilenceMatcher]) -> Result<(), HandError> {
    if matchers.is_empty() || matchers.len() > 50 {
        return Err(invalid("1..50 matchers required"));
    }
    for matcher in matchers {
        matcher.validate()?;
    }
    Ok(())
}

struct SilenceWindow {
    starts_at: chrono::DateTime<chrono::FixedOffset>,
    ends_at: chrono::DateTime<chrono::FixedOffset>,
}

impl SilenceWindow {
    fn parse(input: &SilencesWrite) -> Result<Self, HandError> {
        let parse = |value: Option<&str>| {
            chrono::DateTime::parse_from_rfc3339(value.unwrap_or(""))
                .map_err(|_| invalid("starts_at and ends_at must be RFC3339 timestamps"))
        };
        let starts_at = parse(input.starts_at.as_deref())?;
        let ends_at = parse(input.ends_at.as_deref())?;
        if ends_at <= starts_at
            || ends_at <= chrono::Utc::now()
            || ends_at.signed_duration_since(starts_at) > chrono::Duration::days(31)
        {
            return Err(invalid(
                "silence must end in the future and last <= 31 days",
            ));
        }
        Ok(Self { starts_at, ends_at })
    }
}

fn silence_metadata(input: &SilencesWrite) -> Result<(&str, &str), HandError> {
    let comment = input
        .comment
        .as_deref()
        .filter(|value| !value.trim().is_empty() && value.len() <= 4096)
        .ok_or_else(|| invalid("comment required"))?;
    let author = input.created_by.as_deref().unwrap_or("grafana-assistant");
    if author.is_empty() || author.len() > 128 {
        return Err(invalid("invalid created_by"));
    }
    Ok((comment, author))
}

struct ContactPointWrite<'a> {
    operation: &'a str,
    method: Method,
    path: Vec<&'a str>,
    body: Option<Value>,
    uid: Option<&'a str>,
}

struct TimeIntervalWrite<'a> {
    operation: &'a str,
    method: Method,
    name: &'a str,
    path: Vec<ApiSegment<'a>>,
    body: Option<&'a Value>,
}

fn silence_body(input: &SilencesWrite) -> Result<Value, HandError> {
    validate_silence_matchers(&input.matchers)?;
    let window = SilenceWindow::parse(input)?;
    let (comment, author) = silence_metadata(input)?;
    let mut body = json!({
        "matchers":input.matchers, "startsAt":window.starts_at.to_rfc3339(),
        "endsAt":window.ends_at.to_rfc3339(), "comment":comment, "createdBy":author,
    });
    if let Some(id) = &input.silence_id {
        uid(id)?;
        body["id"] = json!(id);
    }
    Ok(body)
}
fn validate_rule_group_name(group: &str) -> Result<(), HandError> {
    if group.trim().is_empty()
        || group.len() > 256
        || group.chars().any(char::is_control)
        || matches!(group, "." | "..")
        || group.contains(['/', '\\'])
    {
        return Err(invalid("invalid rule group name"));
    }
    Ok(())
}

fn provisioning_prefix<'a>() -> Vec<ApiSegment<'a>> {
    PROVISION.iter().copied().map(ApiSegment::Literal).collect()
}

fn rule_group_path<'a>(folder: &'a str, group: &'a str) -> Result<Vec<ApiSegment<'a>>, HandError> {
    uid(folder)?;
    validate_rule_group_name(group)?;
    let mut path = provisioning_prefix();
    path.extend([
        ApiSegment::Literal("folder"),
        ApiSegment::Literal(folder),
        ApiSegment::Literal("rule-groups"),
        ApiSegment::Opaque(group),
    ]);
    Ok(path)
}

fn validate_policy_receiver(value: &Value, depth: usize, count: usize) -> Result<(), HandError> {
    if depth > 16
        || count > 500
        || !value.is_object()
        || value["receiver"]
            .as_str()
            .is_none_or(|receiver| receiver.trim().is_empty() || receiver.len() > 256)
    {
        return Err(invalid(
            "policy must contain a receiver on each route; maximum depth 16 and 500 routes",
        ));
    }
    Ok(())
}

fn validate_policy_children(
    value: &Value,
    depth: usize,
    count: &mut usize,
) -> Result<(), HandError> {
    let Some(routes) = value.get("routes").filter(|routes| !routes.is_null()) else {
        return Ok(());
    };
    for child in routes
        .as_array()
        .ok_or_else(|| invalid("routes must be an array"))?
    {
        validate_policy_tree(child, depth + 1, count)?;
    }
    Ok(())
}

fn validate_policy_tree(value: &Value, depth: usize, count: &mut usize) -> Result<(), HandError> {
    *count += 1;
    validate_policy_receiver(value, depth, *count)?;
    validate_policy_children(value, depth, count)
}

async fn read_rule_group(c: &JsonHttp, p: &RulesRead) -> Result<Value, HandError> {
    if p.datasource_uid.is_some() {
        return Err(invalid("only Grafana-managed rule groups supported"));
    }
    let path = rule_group_path(&p.folder_uid, &p.rule_group)?;
    Ok(c.json_response(Method::GET, &path, &[], None).await?.body)
}

async fn read_rule_config(c: &JsonHttp, p: &RulesRead) -> Result<Value, HandError> {
    let id = selected(p.rule_uid.as_deref())?;
    if p.datasource_uid.is_some() {
        return Err(invalid("get supports Grafana-managed rules only"));
    }
    c.json(
        Method::GET,
        &route(PROVISION, &["alert-rules", id]),
        &[],
        None,
    )
    .await
}

async fn read_rule_versions(c: &JsonHttp, p: &RulesRead) -> Result<Value, HandError> {
    let id = selected(p.rule_uid.as_deref())?;
    if p.datasource_uid.is_some() {
        return Err(invalid("versions supports Grafana-managed rules only"));
    }
    c.json(
        Method::GET,
        &[
            "api", "ruler", "grafana", "api", "v1", "rule", id, "versions",
        ],
        &[],
        None,
    )
    .await
}

fn rule_list_source(p: &RulesRead) -> Result<&str, HandError> {
    if !(1..=200).contains(&p.rule_limit)
        || p.limit_alerts > 200
        || p.states.len() > 6
        || p.cursor.len() > 2048
        || (!p.search_folder.is_empty() && !p.folder_uid.is_empty())
        || !matches!(p.rule_type.as_str(), "" | "alerting" | "recording")
    {
        return Err(invalid("invalid alert filter or limit"));
    }
    if !p.folder_uid.is_empty() {
        uid(&p.folder_uid)?;
    }
    let ds = p.datasource_uid.as_deref().unwrap_or("grafana");
    uid(ds)?;
    Ok(ds)
}

fn rule_list_states<'a>(
    p: &'a RulesRead,
    query: &mut Vec<(&'static str, &'a str)>,
) -> Result<(), HandError> {
    for state in &p.states {
        if !matches!(
            state.as_str(),
            "firing" | "pending" | "normal" | "recovering" | "nodata" | "error"
        ) {
            return Err(invalid("invalid alert state"));
        }
        query.push(("state", state.as_str()));
    }
    Ok(())
}

fn append_rule_list_filters<'a>(p: &'a RulesRead, query: &mut Vec<(&'static str, &'a str)>) {
    for (key, value) in [
        ("folder_uid", &p.folder_uid),
        ("rule_group", &p.rule_group),
        ("search.folder", &p.search_folder),
        ("search.rule_name", &p.search_rule_name),
        ("rule_type", &p.rule_type),
        ("group_next_token", &p.cursor),
    ] {
        if !value.is_empty() {
            query.push((key, value.as_str()));
        }
    }
}

fn rule_list_query<'a>(
    p: &'a RulesRead,
    limit: &'a str,
    alerts: &'a str,
) -> Result<Vec<(&'static str, &'a str)>, HandError> {
    let mut query = vec![
        ("includeInternalLabels", "true"),
        ("rule_limit", limit),
        ("limit_alerts", alerts),
    ];
    append_rule_list_filters(p, &mut query);
    rule_list_states(p, &mut query)?;
    Ok(query)
}

async fn list_rules(c: &JsonHttp, p: &RulesRead) -> Result<Value, HandError> {
    let ds = rule_list_source(p)?;
    let limit = p.rule_limit.to_string();
    let alerts = p.limit_alerts.to_string();
    let query = rule_list_query(p, &limit, &alerts)?;
    let data = c
        .json(
            Method::GET,
            &["api", "prometheus", ds, "api", "v1", "rules"],
            &query,
            None,
        )
        .await?;
    if data["status"].as_str() != Some("success") {
        return Err(HandError::InvalidResponse);
    }
    Ok(data)
}
fn validate_local_routing(input: &RoutingRead) -> Result<(), HandError> {
    if input.datasource_uid.is_some() {
        return Err(invalid(
            "external alertmanager routing is not yet supported",
        ));
    }
    Ok(())
}

fn contact_point_name(input: &RoutingRead) -> Result<Option<&str>, HandError> {
    match input.operation.as_str() {
        "get_contact_point" => input
            .contact_point_title
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(Some)
            .ok_or_else(|| invalid("contact_point_title required")),
        "get_contact_points" => Ok(input.name.as_deref()),
        _ => Err(invalid("unknown contact point read operation")),
    }
}

fn validate_contact_point_limit(limit: usize) -> Result<(), HandError> {
    if !(1..=500).contains(&limit) {
        return Err(invalid("invalid contact point limit"));
    }
    Ok(())
}

fn project_contact_points(
    data: &Value,
    name: Option<&str>,
    limit: usize,
    require_one: bool,
) -> Result<Value, HandError> {
    let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
    let results: Vec<_> = rows
        .iter()
        .filter(|row| name.is_none_or(|name| row["name"].as_str() == Some(name)))
        .take(limit)
        .map(|row| {
            project(
                row,
                &["uid", "name", "type", "disableResolveMessage", "provenance"],
            )
        })
        .collect();
    if require_one && results.is_empty() {
        return Err(invalid("contact point not found"));
    }
    Ok(json!(results))
}

async fn read_contact_points(client: &JsonHttp, input: &RoutingRead) -> Result<Value, HandError> {
    validate_contact_point_limit(input.limit)?;
    let name = contact_point_name(input)?;
    let query = name.map(|name| vec![("name", name)]).unwrap_or_default();
    let data = client
        .json(
            Method::GET,
            &route(PROVISION, &["contact-points"]),
            &query,
            None,
        )
        .await?;
    project_contact_points(
        &data,
        name,
        input.limit,
        input.operation == "get_contact_point",
    )
}

fn time_interval_name(input: &RoutingRead) -> Result<&str, HandError> {
    input
        .time_interval_name
        .as_deref()
        .filter(|name| !name.is_empty() && name.len() <= 256)
        .ok_or_else(|| invalid("time_interval_name required"))
}

fn time_interval_path(name: &str) -> Vec<ApiSegment<'_>> {
    let mut path = PROVISION
        .iter()
        .copied()
        .map(ApiSegment::Literal)
        .collect::<Vec<_>>();
    path.extend([
        ApiSegment::Literal("mute-timings"),
        ApiSegment::Opaque(name),
    ]);
    path
}

async fn read_time_interval(client: &JsonHttp, input: &RoutingRead) -> Result<Value, HandError> {
    let name = time_interval_name(input)?;
    Ok(client
        .json_response(Method::GET, &time_interval_path(name), &[], None)
        .await?
        .body)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum RuleWriteOperation {
    Create,
    Update,
    Delete,
    SetGroupInterval,
}

impl RuleWriteOperation {
    fn parse(value: &str) -> Result<Self, HandError> {
        match value {
            "create" => Ok(Self::Create),
            "update" => Ok(Self::Update),
            "delete" => Ok(Self::Delete),
            "set_group_interval" => Ok(Self::SetGroupInterval),
            _ => Err(invalid(
                "operation must be create, update, delete or set_group_interval",
            )),
        }
    }
}

fn rule_write_body(input: &RulesWrite) -> Result<Value, HandError> {
    if input.managed_by != "grafana" {
        return Err(invalid(
            "datasource-managed rule writes are not yet supported",
        ));
    }
    rule_body(input)
}

fn rule_write_route(
    operation: RuleWriteOperation,
    input: &RulesWrite,
) -> Result<Vec<&str>, HandError> {
    match operation {
        RuleWriteOperation::Create => Ok(route(PROVISION, &["alert-rules"])),
        RuleWriteOperation::Update | RuleWriteOperation::Delete => Ok(route(
            PROVISION,
            &["alert-rules", selected(input.rule_uid.as_deref())?],
        )),
        RuleWriteOperation::SetGroupInterval => {
            Err(invalid("group interval uses a separate operation"))
        }
    }
}

fn require_grafana_managed_rules(input: &RulesWrite) -> Result<(), HandError> {
    if input.managed_by != "grafana" {
        return Err(invalid(
            "datasource-managed rule writes are not yet supported",
        ));
    }
    Ok(())
}

fn validate_contact_point(input: &RoutingWrite) -> Result<(), HandError> {
    if input.name.trim().is_empty()
        || input.name.len() > 256
        || input.kind.trim().is_empty()
        || input.kind.len() > 128
    {
        return Err(invalid("contact point name and type required"));
    }
    object(&input.settings)?;
    if input
        .settings
        .as_object()
        .is_none_or(|settings| settings.is_empty())
    {
        return Err(invalid("complete contact point settings required"));
    }
    Ok(())
}

fn contact_point_method(input: &RoutingWrite) -> Result<Method, HandError> {
    match input.operation.as_str() {
        "create_contact_point" => Ok(Method::POST),
        "update_contact_point" => Ok(Method::PUT),
        "delete_contact_point" => Ok(Method::DELETE),
        _ => Err(invalid("unknown contact point operation")),
    }
}

fn contact_point_uid(input: &RoutingWrite) -> Result<Option<&str>, HandError> {
    if let Some(id) = &input.uid {
        uid(id)?;
        if id.len() > 40 {
            return Err(invalid("contact point UID too long"));
        }
    }
    Ok(input.uid.as_deref())
}

fn contact_point_path<'a>(method: &Method, id: Option<&'a str>) -> Result<Vec<&'a str>, HandError> {
    let mut path = route(PROVISION, &["contact-points"]);
    if method != Method::POST {
        path.push(id.ok_or_else(|| invalid("contact point UID required"))?);
    }
    Ok(path)
}

fn time_interval_method(input: &RoutingWrite) -> Result<Method, HandError> {
    match input.operation.as_str() {
        "create_time_interval" => Ok(Method::POST),
        "update_time_interval" => Ok(Method::PUT),
        "delete_time_interval" => Ok(Method::DELETE),
        _ => Err(invalid("unknown time interval operation")),
    }
}

fn write_time_interval_name<'a>(
    input: &'a RoutingWrite,
    method: &Method,
) -> Result<&'a str, HandError> {
    if method == Method::POST {
        input
            .interval
            .as_ref()
            .and_then(|value| value["name"].as_str())
            .ok_or_else(|| invalid("interval name required"))
    } else {
        Ok(&input.name)
    }
}

fn write_time_interval_path<'a>(method: &Method, name: &'a str) -> Vec<ApiSegment<'a>> {
    let mut path = provisioning_prefix();
    path.push(ApiSegment::Literal("mute-timings"));
    if method != Method::POST {
        path.push(ApiSegment::Opaque(name));
    }
    path
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn alert_rules_read(&self, p: &RulesRead) -> Result<Value, HandError> {
        let client = self.client(&p.account_id).await?;
        match p.operation.as_str() {
            "get_group" => read_rule_group(&client, p).await,
            "get" => read_rule_config(&client, p).await,
            "versions" => read_rule_versions(&client, p).await,
            "list" => list_rules(&client, p).await,
            _ => Err(invalid(
                "operation must be list, get, versions or get_group",
            )),
        }
    }
    async fn write_rule_definition(
        &self,
        input: &RulesWrite,
        operation: RuleWriteOperation,
    ) -> Result<Value, HandError> {
        let body = rule_write_body(input)?;
        let client = self
            .client_for_write(&input.account_id, input.disable_provenance)
            .await?;
        let method = if operation == RuleWriteOperation::Create {
            Method::POST
        } else {
            Method::PUT
        };
        let path = rule_write_route(operation, input)?;
        client.json(method, &path, &[], Some(&body)).await
    }

    async fn delete_rule_definition(&self, input: &RulesWrite) -> Result<Value, HandError> {
        let id = selected(input.rule_uid.as_deref())?;
        let path = route(PROVISION, &["alert-rules", id]);
        self.client(&input.account_id)
            .await?
            .json(Method::DELETE, &path, &[], None)
            .await?;
        Ok(json!({"status":"deleted","rule_uid":id}))
    }

    pub async fn alert_rules_write(&self, input: &RulesWrite) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        let operation = RuleWriteOperation::parse(&input.operation)?;
        require_grafana_managed_rules(input)?;
        match operation {
            RuleWriteOperation::SetGroupInterval => self.set_group_interval(input).await,
            RuleWriteOperation::Delete => self.delete_rule_definition(input).await,
            RuleWriteOperation::Create | RuleWriteOperation::Update => {
                self.write_rule_definition(input, operation).await
            }
        }
    }
    fn group_interval_request(
        input: &RulesWrite,
    ) -> Result<(u64, &Value, Vec<ApiSegment<'_>>), HandError> {
        let interval = input
            .interval_seconds
            .filter(|seconds| (10..=86400).contains(seconds))
            .ok_or_else(|| invalid("interval_seconds must be 10..86400"))?;
        let expected = input
            .expected_group
            .as_ref()
            .ok_or_else(|| invalid("expected_group from get_group required"))?;
        object(expected)?;
        Ok((
            interval,
            expected,
            rule_group_path(&input.folder_uid, &input.rule_group)?,
        ))
    }

    fn verify_group_snapshot(
        current: &Value,
        expected: &Value,
        folder: &str,
        group: &str,
    ) -> Result<(), HandError> {
        if current != expected
            || current["folderUid"].as_str() != Some(folder)
            || current["title"].as_str() != Some(group)
            || !current["rules"].is_array()
        {
            return Err(invalid("rule group changed or identity mismatch; reload"));
        }
        Ok(())
    }

    async fn replace_group_interval(
        client: &JsonHttp,
        path: &[ApiSegment<'_>],
        mut current: Value,
        interval: u64,
    ) -> Result<Value, HandError> {
        current["interval"] = json!(interval);
        client
            .json_response(Method::PUT, path, &[], Some(&current))
            .await?;
        Ok(client
            .json_response(Method::GET, path, &[], None)
            .await?
            .body)
    }

    async fn set_group_interval(&self, input: &RulesWrite) -> Result<Value, HandError> {
        let (interval, expected, path) = Self::group_interval_request(input)?;
        let client = self
            .client_for_write(&input.account_id, input.disable_provenance)
            .await?;
        let current = client
            .json_response(Method::GET, &path, &[], None)
            .await?
            .body;
        Self::verify_group_snapshot(&current, expected, &input.folder_uid, &input.rule_group)?;
        // Provisioning replaces the group; preserve every existing rule verbatim.
        let saved = Self::replace_group_interval(&client, &path, current, interval).await?;
        Ok(json!({"group":saved,"preflightCompared":true}))
    }

    async fn read_receiver_resource(
        &self,
        input: &RoutingRead,
        specific: bool,
    ) -> Result<Value, HandError> {
        let uid = if specific {
            Some(
                input
                    .receiver_uid
                    .as_deref()
                    .ok_or_else(|| invalid("receiver_uid required"))?,
            )
        } else {
            None
        };
        self.read_receivers(
            &input.account_id,
            input.namespace.as_deref().unwrap_or("default"),
            uid,
        )
        .await
    }

    async fn read_routing_configuration(
        client: &JsonHttp,
        input: &RoutingRead,
    ) -> Result<Value, HandError> {
        match input.operation.as_str() {
            "get_notification_policies" => {
                client
                    .json(Method::GET, &route(PROVISION, &["policies"]), &[], None)
                    .await
            }
            "get_contact_points" | "get_contact_point" => read_contact_points(client, input).await,
            "get_time_intervals" => {
                client
                    .json(Method::GET, &route(PROVISION, &["mute-timings"]), &[], None)
                    .await
            }
            "get_time_interval" => read_time_interval(client, input).await,
            _ => Err(invalid("unknown routing read operation")),
        }
    }

    pub async fn alert_routing_read(&self, input: &RoutingRead) -> Result<Value, HandError> {
        validate_local_routing(input)?;
        match input.operation.as_str() {
            "list_receivers" => self.read_receiver_resource(input, false).await,
            "get_receiver" => self.read_receiver_resource(input, true).await,
            _ => {
                let client = self.client(&input.account_id).await?;
                Self::read_routing_configuration(&client, input).await
            }
        }
    }
    pub async fn alert_routing_write(&self, p: &RoutingWrite) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if p.managed_by != "grafana" {
            return Err(invalid("only Grafana-managed routing writes are supported"));
        }
        match p.operation.as_str() {
            "create_contact_point" | "update_contact_point" | "delete_contact_point" => {
                self.contact_write(p).await
            }
            "update_notification_policies" | "reset_notification_policies" => {
                self.policy_write(p).await
            }
            "create_time_interval" | "update_time_interval" | "delete_time_interval" => {
                self.interval_write(p).await
            }
            _ => Err(invalid("unknown routing write operation")),
        }
    }

    fn contact_point_body(
        input: &RoutingWrite,
        id: Option<&str>,
    ) -> Result<Option<Value>, HandError> {
        if input.operation == "delete_contact_point" {
            return Ok(None);
        }
        validate_contact_point(input)?;
        let mut body = json!({
            "name":input.name, "type":input.kind, "settings":input.settings,
            "disableResolveMessage":input.disable_resolve_message,
        });
        if let Some(id) = id {
            body["uid"] = json!(id);
        }
        Ok(Some(body))
    }

    fn contact_point_write_plan(input: &RoutingWrite) -> Result<ContactPointWrite<'_>, HandError> {
        let method = contact_point_method(input)?;
        let id = contact_point_uid(input)?;
        let path = contact_point_path(&method, id)?;
        let body = Self::contact_point_body(input, id)?;
        Ok(ContactPointWrite {
            operation: &input.operation,
            method,
            path,
            body,
            uid: id,
        })
    }

    fn contact_point_write_result(result: &Value, plan: &ContactPointWrite<'_>) -> Value {
        let mut output = project(result, &["uid", "name", "type"]);
        output["operation"] = json!(plan.operation);
        if let Some(id) = plan.uid {
            output["uid"] = json!(id);
        }
        output
    }

    async fn contact_write(&self, input: &RoutingWrite) -> Result<Value, HandError> {
        let plan = Self::contact_point_write_plan(input)?;
        let client = self
            .client_for_write(&input.account_id, input.disable_provenance)
            .await?;
        let result = client
            .json(plan.method.clone(), &plan.path, &[], plan.body.as_ref())
            .await?;
        Ok(Self::contact_point_write_result(&result, &plan))
    }

    fn policy_write_input(input: &RoutingWrite) -> Result<(&Value, Option<&Value>), HandError> {
        let expected = input
            .expected_policy
            .as_ref()
            .ok_or_else(|| invalid("expected_policy from get_notification_policies is required"))?;
        object(expected)?;
        let replacement = match input.operation.as_str() {
            "update_notification_policies" => Some(Self::policy_replacement(input)?),
            "reset_notification_policies" => None,
            _ => return Err(invalid("unknown notification policy operation")),
        };
        Ok((expected, replacement))
    }

    fn policy_replacement(input: &RoutingWrite) -> Result<&Value, HandError> {
        let value = input
            .policy
            .as_ref()
            .ok_or_else(|| invalid("complete policy tree required"))?;
        object(value)?;
        validate_policy_tree(value, 0, &mut 0)?;
        Ok(value)
    }

    async fn apply_policy_replacement(
        client: &JsonHttp,
        expected: &Value,
        replacement: Option<&Value>,
    ) -> Result<Value, HandError> {
        let path = route(PROVISION, &["policies"]);
        let current = client.json(Method::GET, &path, &[], None).await?;
        if &current != expected {
            return Err(invalid(
                "notification policies changed; reload before replacing",
            ));
        }
        let method = if replacement.is_some() {
            Method::PUT
        } else {
            Method::DELETE
        };
        client.json(method, &path, &[], replacement).await?;
        // The provisioning API has no documented CAS token; this is a preflight comparison.
        client.json(Method::GET, &path, &[], None).await
    }

    async fn policy_write(&self, input: &RoutingWrite) -> Result<Value, HandError> {
        let (expected, replacement) = Self::policy_write_input(input)?;
        let client = self
            .client_for_write(&input.account_id, input.disable_provenance)
            .await?;
        let policy = Self::apply_policy_replacement(&client, expected, replacement).await?;
        Ok(json!({
            "operation":input.operation, "policy":policy, "preflightCompared":true,
        }))
    }

    fn validate_time_interval_name(name: &str) -> Result<(), HandError> {
        if name.trim().is_empty()
            || name.len() > 256
            || name.chars().any(char::is_control)
            || matches!(name, "." | "..")
            || name.contains(['/', '\\'])
        {
            return Err(invalid("invalid interval name"));
        }
        Ok(())
    }

    fn time_interval_write_plan(input: &RoutingWrite) -> Result<TimeIntervalWrite<'_>, HandError> {
        let method = time_interval_method(input)?;
        let name = write_time_interval_name(input, &method)?;
        Self::validate_time_interval_name(name)?;
        let body = Self::validated_time_interval(input, method.clone(), name)?;
        let path = write_time_interval_path(&method, name);
        Ok(TimeIntervalWrite {
            operation: &input.operation,
            method,
            name,
            path,
            body,
        })
    }

    fn validated_time_interval<'a>(
        input: &'a RoutingWrite,
        method: Method,
        name: &str,
    ) -> Result<Option<&'a Value>, HandError> {
        if method == Method::DELETE {
            return Ok(None);
        }
        let interval = input
            .interval
            .as_ref()
            .ok_or_else(|| invalid("complete interval object required"))?;
        object(interval)?;
        if interval["name"].as_str() != Some(name)
            || interval["time_intervals"]
                .as_array()
                .is_none_or(|entries| entries.is_empty() || entries.len() > 100)
        {
            return Err(invalid(
                "interval name and 1..100 time_intervals required; rename is not supported",
            ));
        }
        Ok(Some(interval))
    }

    async fn interval_write(&self, input: &RoutingWrite) -> Result<Value, HandError> {
        let plan = Self::time_interval_write_plan(input)?;
        let client = self
            .client_for_write(&input.account_id, input.disable_provenance)
            .await?;
        let response = client
            .json_response(plan.method, &plan.path, &[], plan.body)
            .await?;
        Ok(json!({
            "operation":plan.operation, "name":plan.name, "status":response.status,
        }))
    }
    fn silence_list_filters(input: &SilencesRead) -> Result<Vec<String>, HandError> {
        if input.matchers.len() > 50 {
            return Err(invalid("too many matchers"));
        }
        let mut filters = input
            .matchers
            .iter()
            .map(SilenceMatcher::filter)
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(id) = &input.rule_uid {
            uid(id)?;
            filters.push(format!("__alert_rule_uid__={}", json!(id)));
        }
        Ok(filters)
    }

    async fn read_silence_list(
        client: &JsonHttp,
        input: &SilencesRead,
    ) -> Result<Value, HandError> {
        let filters = Self::silence_list_filters(input)?;
        let query = filters
            .iter()
            .map(|filter| ("filter", filter.as_str()))
            .collect::<Vec<_>>();
        client
            .json(Method::GET, &route(SILENCES, &["silences"]), &query, None)
            .await
    }

    async fn read_silence(client: &JsonHttp, input: &SilencesRead) -> Result<Value, HandError> {
        let id = selected(input.silence_id.as_deref())?;
        client
            .json(Method::GET, &route(SILENCES, &["silence", id]), &[], None)
            .await
    }

    fn validated_silence_write(input: &SilencesWrite) -> Result<Value, HandError> {
        match input.operation.as_str() {
            "create" if input.silence_id.is_some() => {
                Err(invalid("create must not include a silence ID"))
            }
            "create" => silence_body(input),
            "update" => {
                selected(input.silence_id.as_deref())?;
                silence_body(input)
            }
            _ => Err(invalid("operation must be create or update")),
        }
    }

    pub async fn alert_silences_read(&self, input: &SilencesRead) -> Result<Value, HandError> {
        let client = self.client(&input.account_id).await?;
        match input.operation.as_str() {
            "get" => Self::read_silence(&client, input).await,
            "list" => Self::read_silence_list(&client, input).await,
            _ => Err(invalid("operation must be list or get")),
        }
    }
    async fn create_or_update_silence(&self, input: &SilencesWrite) -> Result<Value, HandError> {
        let body = Self::validated_silence_write(input)?;
        self.client(&input.account_id)
            .await?
            .json(
                Method::POST,
                &route(SILENCES, &["silences"]),
                &[],
                Some(&body),
            )
            .await
    }

    async fn delete_silence(&self, input: &SilencesWrite) -> Result<Value, HandError> {
        let id = selected(input.silence_id.as_deref())?;
        self.client(&input.account_id)
            .await?
            .json(
                Method::DELETE,
                &route(SILENCES, &["silence", id]),
                &[],
                None,
            )
            .await?;
        Ok(json!({"status":"deleted","silence_id":id}))
    }

    pub async fn alert_silences_write(&self, input: &SilencesWrite) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        match input.operation.as_str() {
            "create" | "update" => self.create_or_update_silence(input).await,
            "delete" => self.delete_silence(input).await,
            _ => Err(invalid("operation must be create, update or delete")),
        }
    }
}

#[cfg(test)]
mod routing_read_contracts {
    use super::*;

    fn request(operation: &str) -> RoutingRead {
        RoutingRead {
            account_id: "fixture".into(),
            operation: operation.into(),
            datasource_uid: None,
            name: None,
            contact_point_title: None,
            time_interval_name: None,
            receiver_uid: None,
            namespace: None,
            limit: 100,
        }
    }

    #[test]
    fn contact_point_reads_validate_names_and_project_safe_fields() {
        let mut input = request("get_contact_point");
        assert!(contact_point_name(&input).is_err());
        input.contact_point_title = Some("PagerDuty".into());
        assert_eq!(contact_point_name(&input).unwrap(), Some("PagerDuty"));
        assert!(validate_contact_point_limit(0).is_err());
        assert!(validate_contact_point_limit(501).is_err());

        let data = json!([
            {"uid":"pd","name":"PagerDuty","type":"pagerduty","secureSettings":{"token":"secret"}},
            {"uid":"slack","name":"Slack","type":"slack"}
        ]);
        let projected = project_contact_points(&data, Some("PagerDuty"), 10, true).unwrap();
        assert_eq!(projected.as_array().unwrap().len(), 1);
        assert!(projected[0].get("secureSettings").is_none());
        assert!(project_contact_points(&data, Some("Missing"), 10, true).is_err());
    }

    #[test]
    fn routing_reads_reject_external_datasources_and_bound_interval_names() {
        let mut input = request("get_time_interval");
        assert!(time_interval_name(&input).is_err());
        input.time_interval_name = Some("quiet-hours".into());
        assert_eq!(time_interval_name(&input).unwrap(), "quiet-hours");
        input.time_interval_name = Some("x".repeat(257));
        assert!(time_interval_name(&input).is_err());
        input.datasource_uid = Some("external".into());
        assert!(validate_local_routing(&input).is_err());
        assert_eq!(time_interval_path("quiet-hours").len(), PROVISION.len() + 2);
    }
}

#[cfg(test)]
mod rule_contracts {
    use super::*;

    fn request() -> RulesWrite {
        serde_json::from_value(json!({
            "account_id": "fixture", "operation": "create",
            "title": "CPU", "rule_group": "ops", "folder_uid": "ops",
            "condition": "A", "data": [{"datasourceUid": "prom", "model": {"expr": "up"}}],
            "no_data_state": "NoData", "exec_err_state": "Error",
            "for": "5m", "org_id": 1
        }))
        .expect("valid rule request")
    }

    #[test]
    fn rule_body_generates_consistent_reference_and_time_window() {
        let p = request();
        let body = rule_body(&p).unwrap();
        assert_eq!(body["data"][0]["refId"], "A");
        assert_eq!(body["data"][0]["model"]["refId"], "A");
        assert_eq!(
            body["data"][0]["relativeTimeRange"],
            json!({"from": 600, "to": 0})
        );
        assert_eq!(body["noDataState"], "NoData");
        assert_eq!(body["execErrState"], "Error");
    }

    #[test]
    fn duplicate_refs_and_missing_condition_fail_before_provider_write() {
        let mut p = request();
        p.data
            .push(json!({"datasourceUid": "prom", "refId": "A", "model": {}}));
        assert!(rule_body(&p).is_err());
        p.data.truncate(1);
        p.condition = "not-a-query".into();
        assert!(rule_body(&p).is_err());
    }

    #[test]
    fn relative_windows_reject_inverted_ranges_and_default_for_expressions() {
        let mut p = request();
        p.data[0]["relativeTimeRange"] = json!({"from": 1, "to": 5});
        assert!(rule_body(&p).is_err());
        p.data[0]
            .as_object_mut()
            .unwrap()
            .remove("relativeTimeRange");
        p.data[0]["datasourceUid"] = json!("__expr__");
        let body = rule_body(&p).unwrap();
        assert_eq!(
            body["data"][0]["relativeTimeRange"],
            json!({"from": 0, "to": 0})
        );
    }

    #[test]
    fn optional_rule_fields_preserve_native_keys_and_bounds() {
        let mut p = request();
        p.rule_uid = Some("selected".into());
        p.keep_firing_for = Some("10m".into());
        p.record = Some(json!({"metric": "cpu:rate"}));
        let body = rule_body(&p).unwrap();
        assert_eq!(body["uid"], "selected");
        assert_eq!(body["keepFiringFor"], "10m");
        assert_eq!(body["record"]["metric"], "cpu:rate");
    }

    #[test]
    fn list_rule_filters_keep_state_and_reject_cross_filter_ambiguity() {
        let mut p: RulesRead =
            serde_json::from_value(json!({"account_id": "fixture", "operation": "list"})).unwrap();
        p.states = vec!["firing".into(), "recovering".into()];
        assert_eq!(rule_list_source(&p).unwrap(), "grafana");
        let q = rule_list_query(&p, "200", "0").unwrap();
        assert_eq!(q.iter().filter(|(k, _)| *k == "state").count(), 2);
        p.search_folder = "ops".into();
        p.folder_uid = "folder".into();
        assert!(rule_list_source(&p).is_err());
    }

    #[test]
    fn alert_list_rejects_unknown_status_and_invalid_limits() {
        let mut p: RulesRead =
            serde_json::from_value(json!({"account_id": "fixture", "operation": "list"})).unwrap();
        p.states.push("undocumented-status".into());
        assert!(rule_list_query(&p, "200", "0").is_err());
        p.states.clear();
        p.rule_limit = 201;
        assert!(rule_list_source(&p).is_err());
    }
}
