//! Public OnCall v1 protocol, constrained to the selected Grafana origin.
//! Cross-origin forwarding and OBO are intentionally not implicit.
use crate::grafana::{GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp};
use reqwest::{Method, Url};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) fn same_origin_endpoint(grafana: &str, oncall: &str) -> Result<Url, HandError> {
    let base = Url::parse(grafana).map_err(|_| HandError::Configuration)?;
    let mut u = Url::parse(oncall).map_err(|_| HandError::InvalidResponse)?;
    if u.origin() != base.origin()
        || !matches!(u.scheme(), "http" | "https")
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(invalid(
            "OnCall endpoint must share Grafana scheme, host and port; cross-origin credentials require explicit account configuration",
        ));
    }
    let path = u.path().trim_end_matches('/');
    if path.len() > 1024
        || path.split('/').skip(1).any(|s| {
            s.is_empty()
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })
    {
        return Err(invalid("invalid OnCall endpoint path"));
    }
    let path = if path.ends_with("/api/v1") {
        path.to_owned()
    } else {
        format!("{path}/api/v1")
    };
    u.set_path(&path);
    Ok(u)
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
fn filter(
    q: &mut BTreeMap<&'static str, String>,
    name: &'static str,
    v: Option<&str>,
    identifier: bool,
) -> Result<(), HandError> {
    if let Some(v) = v {
        if identifier {
            uid(v)?;
        } else if v.is_empty() || v.len() > 512 || v.chars().any(char::is_control) {
            return Err(invalid("invalid OnCall filter"));
        }
        q.insert(name, v.into());
    }
    Ok(())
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
    c: &JsonHttp,
    resource: &str,
    q: BTreeMap<&str, String>,
    labels: &[String],
    project: fn(&Value) -> Result<Value, HandError>,
) -> Result<Value, HandError> {
    let mut pairs = q.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>();
    pairs.extend(labels.iter().map(|v| ("label", v.as_str())));
    let v = c
        .json_trailing(Method::GET, &[resource], &pairs, None)
        .await?;
    let rows = v["results"].as_array().ok_or(HandError::InvalidResponse)?;
    let items = rows
        .iter()
        .take(500)
        .map(project)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(
        json!({"items":items,"hasMore":v["next"].as_str().is_some_and(|s|!s.is_empty())||rows.len()>500,"truncated":rows.len()>500}),
    )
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
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn oncall_schedules(&self, p: &OnCallSchedules) -> Result<Value, HandError> {
        let mut q = page(p.page)?;
        filter(&mut q, "team_id", p.team_id.as_deref(), true)?;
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
    pub async fn oncall_shift(&self, p: &OnCallShift) -> Result<Value, HandError> {
        uid(&p.shift_id)?;
        let c = self.oncall_client(&p.account_id).await?;
        projection(
            &one(&c, "on_call_shifts", &p.shift_id).await?,
            &[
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
            ],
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
        filter(&mut q, "username", p.username.as_deref(), false)?;
        if let Some(id) = &p.user_id {
            uid(id)?;
        }
        let c = self.oncall_client(&p.account_id).await?;
        if let Some(id) = &p.user_id {
            return Ok(json!({"items":[user(&one(&c,"users",id).await?)?],"hasMore":false}));
        }
        list(&c, "users", q, &[], user).await
    }
    pub async fn alert_groups(&self, p: &AlertGroups) -> Result<Value, HandError> {
        let mut q = page(p.page)?;
        for (k, v) in [
            ("id", &p.id),
            ("route_id", &p.route_id),
            ("integration_id", &p.integration_id),
            ("team_id", &p.team_id),
        ] {
            filter(&mut q, k, v.as_deref(), true)?;
        }
        if p.state
            .as_deref()
            .is_some_and(|s| !matches!(s, "new" | "acknowledged" | "resolved" | "silenced"))
        {
            return Err(invalid("invalid alert group state"));
        }
        if let Some(s) = &p.started_at {
            validate_time(s)?;
        }
        for (k, v) in [
            ("state", &p.state),
            ("started_at", &p.started_at),
            ("name", &p.name),
        ] {
            filter(&mut q, k, v.as_deref(), false)?;
        }
        if p.labels.len() > 50
            || p.labels
                .iter()
                .any(|s| s.len() > 512 || !s.contains(':') || s.chars().any(char::is_control))
        {
            return Err(invalid("invalid alert labels"));
        }
        list(
            &self.oncall_client(&p.account_id).await?,
            "alert_groups",
            q,
            &p.labels,
            group,
        )
        .await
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
    pub async fn update_alert_group(&self, p: &UpdateAlertGroup) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        uid(&p.alert_group_id)?;
        let action = match p.state.as_str() {
            "acknowledged" => "acknowledge",
            "unacknowledged" => "unacknowledge",
            "resolved" => "resolve",
            "unresolved" => "unresolve",
            _ => return Err(invalid("invalid transition")),
        };
        let c = self.oncall_client(&p.account_id).await?;
        // Upstream public actions have no trailing slash; never retry a write.
        c.json(
            Method::POST,
            &["alert_groups", &p.alert_group_id, action],
            &[],
            None,
        )
        .await?;
        let result = one(&c, "alert_groups", &p.alert_group_id).await;
        Ok(match result {
            Ok(v) => {
                json!({"alertGroupId":p.alert_group_id,"action":action,"updated":true,"state":v["state"]})
            }
            Err(_) => {
                json!({"alertGroupId":p.alert_group_id,"action":action,"updated":true,"stateWarning":"action accepted; readback failed; do not retry automatically"})
            }
        })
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
        assert!(same_origin_endpoint("https://g.test", "https://other.test/oncall").is_err());
        assert!(same_origin_endpoint("https://g.test", "http://g.test/oncall").is_err());
        assert!(same_origin_endpoint("https://g.test", "https://g.test/oncall?x=y").is_err());
    }
}
