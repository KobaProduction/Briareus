//! Public OnCall v1 protocol, constrained to the selected Grafana origin.
//! Cross-origin forwarding and OBO are intentionally not implicit.
use crate::grafana::{GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp};
use reqwest::{Method, Url};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn parsed_http_origin(raw: &str, parse_error: HandError) -> Result<Url, HandError> {
    Url::parse(raw).map_err(|_| parse_error)
}

fn validate_oncall_origin(url: &Url) -> Result<(), HandError> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "OnCall endpoint must share Grafana scheme, host and port; cross-origin credentials require explicit account configuration",
        ));
    }
    Ok(())
}

fn validate_oncall_path(url: &Url) -> Result<(), HandError> {
    let path = url.path().trim_end_matches('/');
    if path.len() > 1024
        || path
            .split('/')
            .skip(1)
            .any(|segment| !valid_oncall_path_segment(segment))
    {
        return Err(invalid("invalid OnCall endpoint path"));
    }
    Ok(())
}

fn valid_oncall_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn oncall_api_path(path: &str) -> String {
    let path = path.trim_end_matches('/');
    if path.ends_with("/api/v1") {
        path.to_owned()
    } else {
        format!("{path}/api/v1")
    }
}

pub(crate) fn same_origin_endpoint(grafana: &str, oncall: &str) -> Result<Url, HandError> {
    let base = parsed_http_origin(grafana, HandError::Configuration)?;
    let mut target = parsed_http_origin(oncall, HandError::InvalidResponse)?;
    validate_oncall_origin(&target)?;
    if base.origin() != target.origin() {
        return Err(invalid(
            "OnCall endpoint must share Grafana scheme, host and port; cross-origin credentials require explicit account configuration",
        ));
    }
    validate_oncall_path(&target)?;
    let path = oncall_api_path(target.path());
    target.set_path(&path);
    Ok(target)
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OnCallSchedules {
    #[serde(rename = "account_id")]
    pub account_id: String,
    team_id: Option<String>,
    schedule_id: Option<String>,
    page: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OnCallShift {
    #[serde(rename = "account_id")]
    pub account_id: String,
    shift_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CurrentUsers {
    #[serde(rename = "account_id")]
    pub account_id: String,
    schedule_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OnCallTeams {
    pub account_id: String,
    page: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OnCallUsers {
    #[serde(rename = "account_id")]
    pub account_id: String,
    user_id: Option<String>,
    username: Option<String>,
    page: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertGroups {
    #[serde(rename = "account_id")]
    pub account_id: String,
    id: Option<String>,
    route_id: Option<String>,
    integration_id: Option<String>,
    state: Option<String>,
    team_id: Option<String>,
    started_at: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    name: Option<String>,
    page: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertGroup {
    #[serde(rename = "account_id")]
    pub account_id: String,
    alert_group_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateAlertGroup {
    #[serde(rename = "account_id")]
    pub account_id: String,
    alert_group_id: String,
    state: String,
    #[serde(default)]
    confirm: bool,
}
fn projection(v: &Value, keys: &[&str]) -> Result<Value, HandError> {
    let obj = v.as_object().ok_or(HandError::InvalidResponse)?;
    if obj
        .get("id")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(HandError::InvalidResponse);
    }
    Ok(Value::Object(
        keys.iter()
            .filter_map(|k| obj.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    ))
}
fn schedule(v: &Value) -> Result<Value, HandError> {
    let v = projection(v, &["id", "name", "team_id", "time_zone", "shifts"])?;
    Ok(
        json!({"id":v["id"],"name":v["name"],"teamId":v["team_id"],"timezone":v["time_zone"],"shifts":v["shifts"].as_array().cloned().unwrap_or_default()}),
    )
}
fn user(v: &Value) -> Result<Value, HandError> {
    projection(v, &["id", "username", "role", "email", "teams"])
}
fn group(v: &Value) -> Result<Value, HandError> {
    projection(
        v,
        &[
            "id",
            "integration_id",
            "route_id",
            "alerts_count",
            "state",
            "created_at",
            "resolved_at",
            "acknowledged_at",
            "title",
        ],
    )
}
fn page(n: Option<u32>) -> Result<BTreeMap<&'static str, String>, HandError> {
    let n = n.unwrap_or(1);
    if !(1..=10000).contains(&n) {
        return Err(invalid("page must be 1..10000"));
    }
    Ok(BTreeMap::from([("page", n.to_string())]))
}

#[derive(Clone, Copy)]
enum OnCallFilterKind {
    Identifier,
    Text,
}
fn filter(
    query: &mut BTreeMap<&'static str, String>,
    name: &'static str,
    value: Option<&str>,
    kind: OnCallFilterKind,
) -> Result<(), HandError> {
    if let Some(value) = value {
        validate_filter_value(value, kind)?;
        query.insert(name, value.to_owned());
    }
    Ok(())
}

fn validate_filter_value(value: &str, kind: OnCallFilterKind) -> Result<(), HandError> {
    match kind {
        OnCallFilterKind::Identifier => uid(value),
        OnCallFilterKind::Text
            if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) =>
        {
            Err(invalid("invalid OnCall filter"))
        }
        OnCallFilterKind::Text => Ok(()),
    }
}
async fn one(c: &JsonHttp, resource: &str, id: &str) -> Result<Value, HandError> {
    uid(id)?;
    let v = c
        .json_trailing(Method::GET, &[resource, id], &[], None)
        .await?;
    if v["id"].as_str() != Some(id) {
        return Err(HandError::InvalidResponse);
    }
    Ok(v)
}
async fn list(
    client: &JsonHttp,
    resource: &str,
    query: BTreeMap<&'static str, String>,
    labels: &[String],
    project: fn(&Value) -> Result<Value, HandError>,
) -> Result<Value, HandError> {
    let pairs = list_query_pairs(&query, labels);
    let response = client
        .json_trailing(Method::GET, &[resource], &pairs, None)
        .await?;
    project_list_response(&response, project)
}

fn list_query_pairs<'a>(
    query: &'a BTreeMap<&'static str, String>,
    labels: &'a [String],
) -> Vec<(&'static str, &'a str)> {
    let mut pairs = query
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect::<Vec<_>>();
    pairs.extend(labels.iter().map(|label| ("label", label.as_str())));
    pairs
}

fn project_list_response(
    response: &Value,
    project: fn(&Value) -> Result<Value, HandError>,
) -> Result<Value, HandError> {
    let rows = response["results"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let items = rows
        .iter()
        .take(500)
        .map(project)
        .collect::<Result<Vec<_>, _>>()?;
    let truncated = rows.len() > 500;
    let has_more = truncated
        || response["next"]
            .as_str()
            .is_some_and(|cursor| !cursor.is_empty());
    Ok(json!({"items":items,"hasMore":has_more,"truncated":truncated}))
}
fn validate_time(s: &str) -> Result<(), HandError> {
    let (a, b) = s
        .split_once('_')
        .ok_or_else(|| invalid("startedAt requires start_end"))?;
    let parse = |s: &str| {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
            .map_err(|_| invalid("invalid startedAt timestamp"))
    };
    let (a, b) = (parse(a)?, parse(b)?);
    if b < a || b - a > chrono::Duration::days(31) {
        return Err(invalid("startedAt must be ordered and <=31 days"));
    }
    Ok(())
}
const ONCALL_SHIFT_FIELDS: &[&str] = &[
    "id",
    "team_id",
    "type",
    "name",
    "level",
    "start",
    "duration",
    "until",
    "frequency",
    "users",
    "interval",
    "week_start",
    "by_day",
    "rolling_users",
    "time_zone",
];

fn validate_alert_group_state_and_time(input: &AlertGroups) -> Result<(), HandError> {
    if input
        .state
        .as_deref()
        .is_some_and(|state| !matches!(state, "new" | "acknowledged" | "resolved" | "silenced"))
    {
        return Err(invalid("invalid alert group state"));
    }
    if let Some(started_at) = &input.started_at {
        validate_time(started_at)?;
    }
    Ok(())
}

fn validate_alert_group_labels(input: &AlertGroups) -> Result<(), HandError> {
    if input.labels.len() > 50
        || input.labels.iter().any(|label| {
            label.len() > 512 || !label.contains(':') || label.chars().any(char::is_control)
        })
    {
        return Err(invalid("invalid alert labels"));
    }
    Ok(())
}

fn alert_group_query(input: &AlertGroups) -> Result<BTreeMap<&'static str, String>, HandError> {
    let mut query = page(input.page)?;
    append_identifier_filters(&mut query, input)?;
    validate_alert_group_state_and_time(input)?;
    append_text_filters(&mut query, input)?;
    validate_alert_group_labels(input)?;
    Ok(query)
}

fn append_identifier_filters(
    query: &mut BTreeMap<&'static str, String>,
    input: &AlertGroups,
) -> Result<(), HandError> {
    for (name, value) in [
        ("id", &input.id),
        ("route_id", &input.route_id),
        ("integration_id", &input.integration_id),
        ("team_id", &input.team_id),
    ] {
        filter(query, name, value.as_deref(), OnCallFilterKind::Identifier)?;
    }
    Ok(())
}

fn append_text_filters(
    query: &mut BTreeMap<&'static str, String>,
    input: &AlertGroups,
) -> Result<(), HandError> {
    for (name, value) in [
        ("state", &input.state),
        ("started_at", &input.started_at),
        ("name", &input.name),
    ] {
        filter(query, name, value.as_deref(), OnCallFilterKind::Text)?;
    }
    Ok(())
}

fn alert_group_action(state: &str) -> Result<&'static str, HandError> {
    match state {
        "acknowledged" => Ok("acknowledge"),
        "unacknowledged" => Ok("unacknowledge"),
        "resolved" => Ok("resolve"),
        "unresolved" => Ok("unresolve"),
        _ => Err(invalid("invalid transition")),
    }
}

fn alert_group_update_result(id: &str, action: &str, readback: Result<Value, HandError>) -> Value {
    match readback {
        Ok(value) => json!({
            "alertGroupId":id, "action":action, "updated":true, "state":value["state"],
        }),
        Err(_) => json!({
            "alertGroupId":id, "action":action, "updated":true,
            "stateWarning":"action accepted; readback failed; do not retry automatically",
        }),
    }
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn oncall_schedules(&self, p: &OnCallSchedules) -> Result<Value, HandError> {
        let mut q = page(p.page)?;
        filter(
            &mut q,
            "team_id",
            p.team_id.as_deref(),
            OnCallFilterKind::Identifier,
        )?;
        if let Some(id) = &p.schedule_id {
            uid(id)?;
        }
        let c = self.oncall_client(&p.account_id).await?;
        if let Some(id) = &p.schedule_id {
            return Ok(
                json!({"items":[schedule(&one(&c,"schedules",id).await?)?],"hasMore":false}),
            );
        }
        list(&c, "schedules", q, &[], schedule).await
    }
    pub async fn oncall_shift(&self, input: &OnCallShift) -> Result<Value, HandError> {
        uid(&input.shift_id)?;
        let client = self.oncall_client(&input.account_id).await?;
        projection(
            &one(&client, "on_call_shifts", &input.shift_id).await?,
            ONCALL_SHIFT_FIELDS,
        )
    }
    pub async fn current_oncall_users(&self, p: &CurrentUsers) -> Result<Value, HandError> {
        uid(&p.schedule_id)?;
        let c = self.oncall_client(&p.account_id).await?;
        let s = one(&c, "schedules", &p.schedule_id).await?;
        let ids = s["on_call_now"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        if ids.len() > 50 {
            return Err(invalid("on-call user fan-out exceeds 50"));
        }
        let mut users = Vec::new();
        for v in ids {
            let id = v.as_str().ok_or(HandError::InvalidResponse)?;
            users.push(user(&one(&c, "users", id).await?)?);
        }
        Ok(json!({"scheduleId":p.schedule_id,"scheduleName":s["name"],"users":users}))
    }
    pub async fn oncall_teams(&self, p: &OnCallTeams) -> Result<Value, HandError> {
        let q = page(p.page)?;
        list(
            &self.oncall_client(&p.account_id).await?,
            "teams",
            q,
            &[],
            |v| projection(v, &["id", "name", "email"]),
        )
        .await
    }
    pub async fn oncall_users(&self, p: &OnCallUsers) -> Result<Value, HandError> {
        let mut q = page(p.page)?;
        filter(
            &mut q,
            "username",
            p.username.as_deref(),
            OnCallFilterKind::Text,
        )?;
        if let Some(id) = &p.user_id {
            uid(id)?;
        }
        let c = self.oncall_client(&p.account_id).await?;
        if let Some(id) = &p.user_id {
            return Ok(json!({"items":[user(&one(&c,"users",id).await?)?],"hasMore":false}));
        }
        list(&c, "users", q, &[], user).await
    }
    pub async fn alert_groups(&self, input: &AlertGroups) -> Result<Value, HandError> {
        let query = alert_group_query(input)?;
        let client = self.oncall_client(&input.account_id).await?;
        list(&client, "alert_groups", query, &input.labels, group).await
    }
    pub async fn alert_group(&self, p: &AlertGroup) -> Result<Value, HandError> {
        uid(&p.alert_group_id)?;
        group(
            &one(
                &self.oncall_client(&p.account_id).await?,
                "alert_groups",
                &p.alert_group_id,
            )
            .await?,
        )
    }
    pub async fn update_alert_group(&self, input: &UpdateAlertGroup) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        uid(&input.alert_group_id)?;
        let action = alert_group_action(&input.state)?;
        let client = self.oncall_client(&input.account_id).await?;
        client
            .json(
                Method::POST,
                &["alert_groups", &input.alert_group_id, action],
                &[],
                None,
            )
            .await?;
        let readback = one(&client, "alert_groups", &input.alert_group_id).await;
        Ok(alert_group_update_result(
            &input.alert_group_id,
            action,
            readback,
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn origin_boundary() {
        assert_eq!(
            same_origin_endpoint("https://g.test/grafana", "https://g.test/oncall")
                .unwrap()
                .as_str(),
            "https://g.test/oncall/api/v1"
        );
        let cross_origin =
            same_origin_endpoint("https://g.test", "https://other.test/oncall").unwrap_err();
        assert!(cross_origin.to_string().contains("cross-origin"));
        assert!(same_origin_endpoint("https://g.test", "http://g.test/oncall").is_err());
        assert!(same_origin_endpoint("https://g.test", "https://g.test/oncall?x=y").is_err());
    }

    #[test]
    fn api_v1_prefix_is_idempotent_and_path_segments_are_restricted() {
        let url = same_origin_endpoint("https://g.test", "https://g.test/oncall/api/v1/").unwrap();
        assert_eq!(url.path(), "/oncall/api/v1");
        assert!(same_origin_endpoint("https://g.test", "https://g.test/oncall/%2Fadmin").is_err());
    }

    fn alert_group_request() -> AlertGroups {
        AlertGroups {
            account_id: "grafana".into(),
            id: Some("group_1".into()),
            route_id: Some("route-1".into()),
            integration_id: Some("integration-1".into()),
            state: Some("acknowledged".into()),
            team_id: Some("team-1".into()),
            started_at: Some("2026-12-01T00:00:00_2026-12-02T00:00:00".into()),
            labels: vec!["service:api".into()],
            name: Some("checkout".into()),
            page: Some(2),
        }
    }

    #[test]
    fn alert_group_query_preserves_typed_filters() {
        let query = alert_group_query(&alert_group_request()).unwrap();
        assert_eq!(query.get("id").map(String::as_str), Some("group_1"));
        assert_eq!(query.get("state").map(String::as_str), Some("acknowledged"));
        assert_eq!(query.get("page").map(String::as_str), Some("2"));
    }

    #[test]
    fn alert_group_query_rejects_invalid_identifiers_and_labels() {
        let mut request = alert_group_request();
        request.id = Some("invalid id".into());
        assert!(alert_group_query(&request).is_err());
        request.id = None;
        request.labels.push("missing-separator".into());
        assert!(alert_group_query(&request).is_err());
    }

    #[test]
    fn list_query_pairs_preserve_repeated_labels() {
        let query = BTreeMap::from([("page", "2".to_owned())]);
        let labels = vec!["env:prod".to_owned(), "team:ops".to_owned()];
        assert_eq!(
            list_query_pairs(&query, &labels),
            vec![("page", "2"), ("label", "env:prod"), ("label", "team:ops")]
        );
    }

    #[test]
    fn list_projection_caps_items_and_marks_truncation() {
        let rows = (0..501)
            .map(|index| json!({"id":format!("user-{index}"),"username":"operator"}))
            .collect::<Vec<_>>();
        let projected = project_list_response(&json!({"results":rows}), user).unwrap();
        assert_eq!(projected["items"].as_array().unwrap().len(), 500);
        assert_eq!(projected["hasMore"], true);
        assert_eq!(projected["truncated"], true);
    }

    #[test]
    fn list_projection_preserves_provider_cursor() {
        let response = json!({"results":[{"id":"user-1","username":"operator"}],"next":"cursor"});
        let projected = project_list_response(&response, user).unwrap();
        assert_eq!(projected["hasMore"], true);
        assert_eq!(projected["truncated"], false);
    }
}
