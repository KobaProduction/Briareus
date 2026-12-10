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
fn silence_body(p: &SilencesWrite) -> Result<Value, HandError> {
    if p.matchers.is_empty() || p.matchers.len() > 50 {
        return Err(invalid("1..50 matchers required"));
    }
    for m in &p.matchers {
        m.validate()?;
    }
    let parse = |s: Option<&str>| {
        chrono::DateTime::parse_from_rfc3339(s.unwrap_or(""))
            .map_err(|_| invalid("starts_at and ends_at must be RFC3339 timestamps"))
    };
    let a = parse(p.starts_at.as_deref())?;
    let b = parse(p.ends_at.as_deref())?;
    if b <= a || b <= chrono::Utc::now() || b.signed_duration_since(a) > chrono::Duration::days(31)
    {
        return Err(invalid(
            "silence must end in the future and last <= 31 days",
        ));
    }
    let comment = p
        .comment
        .as_deref()
        .filter(|v| !v.trim().is_empty() && v.len() <= 4096)
        .ok_or_else(|| invalid("comment required"))?;
    let author = p.created_by.as_deref().unwrap_or("grafana-assistant");
    if author.is_empty() || author.len() > 128 {
        return Err(invalid("invalid created_by"));
    }
    let mut result = json!({"matchers":p.matchers,"startsAt":a.to_rfc3339(),"endsAt":b.to_rfc3339(),"comment":comment,"createdBy":author});
    if let Some(id) = &p.silence_id {
        uid(id)?;
        result["id"] = json!(id);
    }
    Ok(result)
}
fn rule_group_path<'a>(folder: &'a str, group: &'a str) -> Result<Vec<ApiSegment<'a>>, HandError> {
    uid(folder)?;
    if group.trim().is_empty()
        || group.len() > 256
        || group.chars().any(char::is_control)
        || matches!(group, "." | "..")
        || group.contains(['/', '\\'])
    {
        return Err(invalid("invalid rule group name"));
    }
    let mut path = PROVISION
        .iter()
        .copied()
        .map(ApiSegment::Literal)
        .collect::<Vec<_>>();
    path.extend([
        ApiSegment::Literal("folder"),
        ApiSegment::Literal(folder),
        ApiSegment::Literal("rule-groups"),
        ApiSegment::Opaque(group),
    ]);
    Ok(path)
}

fn validate_policy_tree(v: &Value, depth: usize, count: &mut usize) -> Result<(), HandError> {
    *count += 1;
    if depth > 16
        || *count > 500
        || !v.is_object()
        || v["receiver"]
            .as_str()
            .is_none_or(|s| s.trim().is_empty() || s.len() > 256)
    {
        return Err(invalid(
            "policy must contain a receiver on each route; maximum depth 16 and 500 routes",
        ));
    }
    if let Some(routes) = v.get("routes").filter(|v| !v.is_null()) {
        for child in routes
            .as_array()
            .ok_or_else(|| invalid("routes must be an array"))?
        {
            validate_policy_tree(child, depth + 1, count)?;
        }
    }
    Ok(())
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
    pub async fn alert_rules_write(&self, p: &RulesWrite) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if p.managed_by != "grafana" {
            return Err(invalid(
                "datasource-managed rule writes are not yet supported",
            ));
        }
        match p.operation.as_str() {
            "set_group_interval" => self.set_group_interval(p).await,
            "create" | "update" => {
                let body = rule_body(p)?;
                let client = self
                    .client_for_write(&p.account_id, p.disable_provenance)
                    .await?;
                if p.operation == "create" {
                    client
                        .json(
                            Method::POST,
                            &route(PROVISION, &["alert-rules"]),
                            &[],
                            Some(&body),
                        )
                        .await
                } else {
                    let id = selected(p.rule_uid.as_deref())?;
                    client
                        .json(
                            Method::PUT,
                            &route(PROVISION, &["alert-rules", id]),
                            &[],
                            Some(&body),
                        )
                        .await
                }
            }
            "delete" => {
                let id = selected(p.rule_uid.as_deref())?;
                self.client(&p.account_id)
                    .await?
                    .json(
                        Method::DELETE,
                        &route(PROVISION, &["alert-rules", id]),
                        &[],
                        None,
                    )
                    .await?;
                Ok(json!({"status":"deleted","rule_uid":id}))
            }
            _ => Err(invalid(
                "operation must be create, update, delete or set_group_interval",
            )),
        }
    }
    async fn set_group_interval(&self, p: &RulesWrite) -> Result<Value, HandError> {
        let interval = p
            .interval_seconds
            .filter(|n| (10..=86400).contains(n))
            .ok_or_else(|| invalid("interval_seconds must be 10..86400"))?;
        let expected = p
            .expected_group
            .as_ref()
            .ok_or_else(|| invalid("expected_group from get_group required"))?;
        object(expected)?;
        let path = rule_group_path(&p.folder_uid, &p.rule_group)?;
        let c = self
            .client_for_write(&p.account_id, p.disable_provenance)
            .await?;
        let mut current = c.json_response(Method::GET, &path, &[], None).await?.body;
        if &current != expected
            || current["folderUid"].as_str() != Some(&p.folder_uid)
            || current["title"].as_str() != Some(&p.rule_group)
            || !current["rules"].is_array()
        {
            return Err(invalid("rule group changed or identity mismatch; reload"));
        }
        // Preserve the entire existing rule list. The API replaces the group,
        // so never send a partial list or caller-supplied rule mutations here.
        current["interval"] = json!(interval);
        c.json_response(Method::PUT, &path, &[], Some(&current))
            .await?;
        let saved = c.json_response(Method::GET, &path, &[], None).await?.body;
        Ok(json!({"group":saved,"preflightCompared":true}))
    }

    pub async fn alert_routing_read(&self, p: &RoutingRead) -> Result<Value, HandError> {
        if p.datasource_uid.is_some() {
            return Err(invalid(
                "external alertmanager routing is not yet supported",
            ));
        }
        let client = self.client(&p.account_id).await?;
        match p.operation.as_str() {
            "get_notification_policies" => {
                client
                    .json(Method::GET, &route(PROVISION, &["policies"]), &[], None)
                    .await
            }
            "get_contact_points" | "get_contact_point" => {
                if !(1..=500).contains(&p.limit) {
                    return Err(invalid("invalid contact point limit"));
                }
                let name = if p.operation == "get_contact_point" {
                    Some(
                        p.contact_point_title
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| invalid("contact_point_title required"))?,
                    )
                } else {
                    p.name.as_deref()
                };
                let q = name.map(|v| vec![("name", v)]).unwrap_or_default();
                let data = client
                    .json(
                        Method::GET,
                        &route(PROVISION, &["contact-points"]),
                        &q,
                        None,
                    )
                    .await?;
                let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
                let results = rows
                    .iter()
                    .filter(|v| name.is_none_or(|n| v["name"].as_str() == Some(n)))
                    .take(p.limit)
                    .map(|v| {
                        project(
                            v,
                            &["uid", "name", "type", "disableResolveMessage", "provenance"],
                        )
                    })
                    .collect::<Vec<_>>();
                if p.operation == "get_contact_point" && results.is_empty() {
                    return Err(invalid("contact point not found"));
                }
                Ok(json!(results))
            }
            "get_time_intervals" => {
                client
                    .json(Method::GET, &route(PROVISION, &["mute-timings"]), &[], None)
                    .await
            }
            "get_time_interval" => {
                let name = p
                    .time_interval_name
                    .as_deref()
                    .filter(|n| !n.is_empty() && n.len() <= 256)
                    .ok_or_else(|| invalid("time_interval_name required"))?;
                let mut path = PROVISION
                    .iter()
                    .copied()
                    .map(ApiSegment::Literal)
                    .collect::<Vec<_>>();
                path.extend([
                    ApiSegment::Literal("mute-timings"),
                    ApiSegment::Opaque(name),
                ]);
                Ok(client
                    .json_response(Method::GET, &path, &[], None)
                    .await?
                    .body)
            }
            _ => Err(invalid("unknown routing read operation")),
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

    async fn contact_write(&self, p: &RoutingWrite) -> Result<Value, HandError> {
        let id = p.uid.as_deref();
        if let Some(id) = id {
            uid(id)?;
            if id.len() > 40 {
                return Err(invalid("contact point UID too long"));
            }
        }
        let operation = p.operation.as_str();
        let method = match operation {
            "create_contact_point" => Method::POST,
            "update_contact_point" => Method::PUT,
            "delete_contact_point" => Method::DELETE,
            _ => return Err(invalid("unknown contact point operation")),
        };
        let mut path = route(PROVISION, &["contact-points"]);
        if method != Method::POST {
            path.push(id.ok_or_else(|| invalid("contact point UID required"))?);
        }
        let body = if method == Method::DELETE {
            None
        } else {
            if p.name.trim().is_empty()
                || p.name.len() > 256
                || p.kind.trim().is_empty()
                || p.kind.len() > 128
            {
                return Err(invalid("contact point name and type required"));
            }
            object(&p.settings)?;
            if p.settings.as_object().is_none_or(|v| v.is_empty()) {
                return Err(invalid("complete contact point settings required"));
            }
            let mut value = json!({"name":p.name,"type":p.kind,"settings":p.settings,"disableResolveMessage":p.disable_resolve_message});
            if let Some(id) = id {
                value["uid"] = json!(id);
            }
            Some(value)
        };
        let client = self
            .client_for_write(&p.account_id, p.disable_provenance)
            .await?;
        let result = client.json(method, &path, &[], body.as_ref()).await?;
        let mut output = project(&result, &["uid", "name", "type"]);
        output["operation"] = json!(operation);
        if let Some(id) = id {
            output["uid"] = json!(id);
        }
        Ok(output)
    }

    async fn policy_write(&self, p: &RoutingWrite) -> Result<Value, HandError> {
        let expected = p
            .expected_policy
            .as_ref()
            .ok_or_else(|| invalid("expected_policy from get_notification_policies is required"))?;
        object(expected)?;
        let replacement = if p.operation == "update_notification_policies" {
            let value = p
                .policy
                .as_ref()
                .ok_or_else(|| invalid("complete policy tree required"))?;
            object(value)?;
            validate_policy_tree(value, 0, &mut 0)?;
            Some(value)
        } else {
            None
        };
        let client = self
            .client_for_write(&p.account_id, p.disable_provenance)
            .await?;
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
        // Grafana's provisioning API has no documented CAS token here.
        // Return current state, not an assertion of atomic conflict detection.
        let current = client.json(Method::GET, &path, &[], None).await?;
        Ok(json!({"operation":p.operation,"policy":current,"preflightCompared":true}))
    }

    async fn interval_write(&self, p: &RoutingWrite) -> Result<Value, HandError> {
        let operation = p.operation.as_str();
        let method = match operation {
            "create_time_interval" => Method::POST,
            "update_time_interval" => Method::PUT,
            "delete_time_interval" => Method::DELETE,
            _ => return Err(invalid("unknown time interval operation")),
        };
        let name = if method == Method::POST {
            p.interval
                .as_ref()
                .and_then(|v| v["name"].as_str())
                .ok_or_else(|| invalid("interval name required"))?
        } else {
            p.name.as_str()
        };
        if name.trim().is_empty()
            || name.len() > 256
            || name.chars().any(char::is_control)
            || matches!(name, "." | "..")
            || name.contains(['/', '\\'])
        {
            return Err(invalid("invalid interval name"));
        }
        let body = if method == Method::DELETE {
            None
        } else {
            let interval = p
                .interval
                .as_ref()
                .ok_or_else(|| invalid("complete interval object required"))?;
            object(interval)?;
            if interval["name"].as_str() != Some(name)
                || interval["time_intervals"]
                    .as_array()
                    .is_none_or(|a| a.is_empty() || a.len() > 100)
            {
                return Err(invalid(
                    "interval name and 1..100 time_intervals required; rename is not supported",
                ));
            }
            Some(interval)
        };
        let mut path = PROVISION
            .iter()
            .copied()
            .map(ApiSegment::Literal)
            .collect::<Vec<_>>();
        path.push(ApiSegment::Literal("mute-timings"));
        if method != Method::POST {
            path.push(ApiSegment::Opaque(name));
        }
        let result = self
            .client_for_write(&p.account_id, p.disable_provenance)
            .await?
            .json_response(method, &path, &[], body)
            .await?;
        Ok(json!({"operation":operation,"name":name,"status":result.status}))
    }
    pub async fn alert_silences_read(&self, p: &SilencesRead) -> Result<Value, HandError> {
        let client = self.client(&p.account_id).await?;
        match p.operation.as_str() {
            "get" => {
                client
                    .json(
                        Method::GET,
                        &route(SILENCES, &["silence", selected(p.silence_id.as_deref())?]),
                        &[],
                        None,
                    )
                    .await
            }
            "list" => {
                if p.matchers.len() > 50 {
                    return Err(invalid("too many matchers"));
                }
                let mut filters = p
                    .matchers
                    .iter()
                    .map(SilenceMatcher::filter)
                    .collect::<Result<Vec<_>, _>>()?;
                if let Some(id) = &p.rule_uid {
                    uid(id)?;
                    filters.push(format!("__alert_rule_uid__={}", json!(id)));
                }
                let q = filters
                    .iter()
                    .map(|v| ("filter", v.as_str()))
                    .collect::<Vec<_>>();
                client
                    .json(Method::GET, &route(SILENCES, &["silences"]), &q, None)
                    .await
            }
            _ => Err(invalid("operation must be list or get")),
        }
    }
    pub async fn alert_silences_write(&self, p: &SilencesWrite) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        match p.operation.as_str() {
            "create" | "update" => {
                if p.operation == "create" && p.silence_id.is_some() {
                    return Err(invalid("create must not include a silence ID"));
                }
                if p.operation == "update" {
                    selected(p.silence_id.as_deref())?;
                }
                let body = silence_body(p)?;
                self.client(&p.account_id)
                    .await?
                    .json(
                        Method::POST,
                        &route(SILENCES, &["silences"]),
                        &[],
                        Some(&body),
                    )
                    .await
            }
            "delete" => {
                let id = selected(p.silence_id.as_deref())?;
                self.client(&p.account_id)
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
            _ => Err(invalid("operation must be create, update or delete")),
        }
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
