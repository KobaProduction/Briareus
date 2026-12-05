//! Grafana IRM RPC via the selected origin. Contract reference: incident-go
//! c21f107e4c42, as pinned by mcp-grafana v2.5.0.
use crate::grafana::{GrafanaApi, invalid};
use briareus_hand_core::{AccountDirectory, HandError, http::JsonHttp};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncidentList {
    #[serde(rename = "account_id")]
    pub account_id: String,
    limit: Option<u32>,
    #[serde(default)]
    drill: bool,
    status: Option<String>,
    #[serde(default)]
    include_custom_fields: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IncidentGet {
    pub account_id: String,
    id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncidentFields {
    #[serde(rename = "account_id")]
    pub account_id: String,
    #[serde(default)]
    include_archived: bool,
}
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Label {
    label: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    color_hex: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FieldInput {
    field: String,
    values: Vec<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncidentCreate {
    #[serde(rename = "account_id")]
    pub account_id: String,
    title: String,
    severity: String,
    room_prefix: String,
    #[serde(default)]
    is_drill: bool,
    #[serde(default)]
    status: String,
    #[serde(default)]
    attach_caption: String,
    #[serde(default)]
    attach_url: String,
    #[serde(default)]
    labels: Vec<Label>,
    #[serde(default)]
    custom_fields: Vec<FieldInput>,
    #[serde(default)]
    confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncidentUpdate {
    #[serde(rename = "account_id")]
    pub account_id: String,
    incident_id: String,
    status: Option<String>,
    severity: Option<String>,
    title: Option<String>,
    #[serde(default)]
    custom_fields: Vec<FieldInput>,
    #[serde(default)]
    confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncidentActivity {
    #[serde(rename = "account_id")]
    pub account_id: String,
    incident_id: String,
    body: String,
    event_time: Option<String>,
    #[serde(default)]
    confirm: bool,
}
fn required(s: &str, n: usize) -> Result<(), HandError> {
    if s.trim().is_empty() || s.len() > n || s.contains('\0') {
        return Err(invalid("required incident field missing or too long"));
    }
    Ok(())
}
fn incident_status(s: &str) -> Result<(), HandError> {
    if !matches!(s, "active" | "resolved") {
        return Err(invalid("incident status must be active or resolved"));
    }
    Ok(())
}
async fn rpc(c: &JsonHttp, name: &str, body: Value) -> Result<Value, HandError> {
    c.json(
        Method::POST,
        &[
            "api",
            "plugins",
            "grafana-irm-app",
            "resources",
            "api",
            "v1",
            name,
        ],
        &[],
        Some(&body),
    )
    .await
}
async fn definitions(c: &JsonHttp) -> Result<Vec<Value>, HandError> {
    let v = rpc(
        c,
        "FieldsService.GetFields",
        json!({"domainName":"incident"}),
    )
    .await?;
    v["fields"]
        .as_array()
        .cloned()
        .ok_or(HandError::InvalidResponse)
}
fn project(v: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| v.get(*k).map(|x| (k.to_string(), x.clone())))
            .collect(),
    )
}
fn field_projection(f: &Value) -> Value {
    let mut v = project(
        f,
        &[
            "uuid",
            "name",
            "type",
            "description",
            "required",
            "archived",
        ],
    );
    v["options"] = json!(
        f["selectoptions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| project(o, &["uuid", "label", "value", "description"]))
            .collect::<Vec<_>>()
    );
    v
}
fn option_uuid(f: &Value, s: &str) -> Result<String, HandError> {
    let options = f["selectoptions"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let o = options
        .iter()
        .find(|o| o["uuid"].as_str() == Some(s))
        .or_else(|| {
            options.iter().find(|o| {
                ["label", "value"]
                    .iter()
                    .any(|k| o[*k].as_str().is_some_and(|v| v.eq_ignore_ascii_case(s)))
            })
        })
        .ok_or_else(|| invalid("unknown custom field option"))?;
    o["uuid"]
        .as_str()
        .map(str::to_owned)
        .ok_or(HandError::InvalidResponse)
}
fn encode(f: &Value, values: &[String]) -> Result<String, HandError> {
    if values.is_empty() {
        return Ok(String::new());
    }
    if f["type"] == "multi-select" {
        let ids = values
            .iter()
            .map(|s| option_uuid(f, s))
            .collect::<Result<Vec<_>, _>>()?;
        return serde_json::to_string(&ids).map_err(|_| HandError::InvalidResponse);
    }
    if values.len() != 1 {
        return Err(invalid("custom field accepts at most one value"));
    }
    if f["type"] == "single-select" {
        option_uuid(f, &values[0])
    } else {
        Ok(values[0].clone())
    }
}
async fn prepare(c: &JsonHttp, inputs: &[FieldInput]) -> Result<Vec<(String, String)>, HandError> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    if inputs.len() > 50 {
        return Err(invalid("too many incident custom fields"));
    }
    let defs = definitions(c).await?;
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for x in inputs {
        required(&x.field, 512)?;
        if x.values.len() > 50 || x.values.iter().any(|s| s.len() > 8192) {
            return Err(invalid("custom field values exceed limits"));
        }
        let f = defs
            .iter()
            .find(|f| f["uuid"].as_str() == Some(&x.field))
            .or_else(|| {
                defs.iter().find(|f| {
                    ["name", "slug"].iter().any(|k| {
                        f[*k]
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case(&x.field))
                    })
                })
            })
            .ok_or_else(|| invalid("unknown incident custom field"))?;
        if f["archived"] == true || f["immutable"] == true {
            return Err(invalid("archived or immutable incident field"));
        }
        let id = f["uuid"]
            .as_str()
            .ok_or(HandError::InvalidResponse)?
            .to_owned();
        if !seen.insert(id.clone()) {
            return Err(invalid("duplicate incident custom field"));
        }
        result.push((id, encode(f, &x.values)?));
    }
    Ok(result)
}
fn decode(f: &Value, raw: &str) -> Value {
    let label = |id: &str| {
        f["selectoptions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["uuid"].as_str() == Some(id))
            .and_then(|o| o["label"].as_str())
            .unwrap_or(id)
            .to_owned()
    };
    if raw.is_empty() {
        return Value::Null;
    }
    match f["type"].as_str() {
        Some("single-select") => json!(label(raw)),
        Some("multi-select") => serde_json::from_str::<Vec<String>>(raw)
            .map(|a| json!(a.iter().map(|s| label(s)).collect::<Vec<_>>()))
            .unwrap_or_else(|_| json!(raw)),
        _ => json!(raw),
    }
}
fn resolved(f: &Value, raw: &str) -> Value {
    json!({"uuid":f["uuid"],"name":f["name"],"type":f["type"],"value":decode(f,raw)})
}
fn incident(v: &Value) -> Result<Value, HandError> {
    let mut inc = v["incident"]
        .as_object()
        .cloned()
        .ok_or(HandError::InvalidResponse)?;
    if inc
        .get("incidentID")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(HandError::InvalidResponse);
    }
    inc.remove("fieldValues");
    if let Some(assignments) = inc
        .get_mut("incidentMembership")
        .and_then(|v| v.get_mut("assignments"))
        .and_then(Value::as_array_mut)
    {
        assignments.retain(|a| {
            a["roleID"].as_i64().unwrap_or(0) != 0
                || a["user"]["userID"].as_str().is_some_and(|s| !s.is_empty())
        });
    }
    Ok(Value::Object(inc))
}
async fn values(c: &JsonHttp, id: &str) -> Result<Value, HandError> {
    let v = rpc(
        c,
        "FieldsService.GetFieldValues",
        json!({"targetKind":"incident","targetID":id,"domainName":"incident"}),
    )
    .await?;
    let a = v["fieldValues"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    Ok(json!(
        a.iter()
            .map(|v| resolved(&v["field"], v["value"].as_str().unwrap_or("")))
            .collect::<Vec<_>>()
    ))
}
async fn records(
    c: &JsonHttp,
    id: &str,
    fields: Vec<(String, String)>,
    applied: &mut Vec<String>,
) -> Result<(), HandError> {
    for (field, val) in fields {
        rpc(
            c,
            "FieldsService.RecordFieldValue",
            json!({"fieldUUID":field,"value":val,"targetKind":"incident","targetID":id}),
        )
        .await?;
        applied.push(format!("customField:{field}"));
    }
    Ok(())
}
fn incomplete(id: &str, applied: Vec<String>) -> Value {
    json!({"incidentID":id,"applied":applied,"complete":false,"warning":"One or more follow-up calls failed. Re-read the incident before retrying; do not retry create."})
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn list_incidents(&self, p: &IncidentList) -> Result<Value, HandError> {
        let limit = p.limit.unwrap_or(10);
        if !(1..=100).contains(&limit) {
            return Err(invalid("limit must be 1..100"));
        }
        let mut filters = Vec::new();
        if !p.drill {
            filters.push("isdrill:false".to_owned());
        }
        if let Some(s) = &p.status {
            incident_status(s)?;
            filters.push(format!("status:{s}"));
        }
        let c = self.client(&p.account_id).await?;
        let defs = if p.include_custom_fields {
            definitions(&c).await?
        } else {
            Vec::new()
        };
        let map: BTreeMap<_, _> = defs
            .iter()
            .filter_map(|f| f["uuid"].as_str().map(|id| (id, f)))
            .collect();
        let data=rpc(&c,"IncidentsService.QueryIncidentPreviews",json!({"query":{"queryString":filters.join(" "),"orderDirection":"DESC","limit":limit},"includeCustomFieldValues":p.include_custom_fields})).await?;
        let rows = data["incidentPreviews"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        let incidents: Vec<_> = rows
            .iter()
            .take(limit as usize)
            .map(|p| {
                let mut row = project(
                    p,
                    &[
                        "title",
                        "status",
                        "createdTime",
                        "modifiedTime",
                        "incidentStart",
                        "isDrill",
                    ],
                );
                row["incidentId"] = p["incidentID"].clone();
                row["severity"] = p["severityLabel"].clone();
                if !map.is_empty() {
                    row["customFields"] = json!(
                        p["fieldValues"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|v| map
                                .get(v["fieldUUID"].as_str()?)
                                .map(|f| resolved(f, v["value"].as_str().unwrap_or(""))))
                            .collect::<Vec<_>>()
                    );
                }
                row
            })
            .collect();
        Ok(
            json!({"incidents":incidents,"hasMore":data["cursor"]["hasMore"]==true||rows.len()>limit as usize}),
        )
    }
    pub async fn get_incident(&self, p: &IncidentGet) -> Result<Value, HandError> {
        required(&p.id, 256)?;
        let c = self.client(&p.account_id).await?;
        let mut inc = incident(
            &rpc(
                &c,
                "IncidentsService.GetIncident",
                json!({"incidentID":p.id}),
            )
            .await?,
        )?;
        inc["customFields"] = values(&c, &p.id).await?;
        Ok(inc)
    }
    pub async fn list_incident_custom_fields(
        &self,
        p: &IncidentFields,
    ) -> Result<Value, HandError> {
        let c = self.client(&p.account_id).await?;
        Ok(
            json!({"fields":definitions(&c).await?.iter().filter(|f|p.include_archived||f["archived"]!=true).map(field_projection).collect::<Vec<_>>()}),
        )
    }
    pub async fn create_incident(&self, p: &IncidentCreate) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        required(&p.title, 512)?;
        required(&p.severity, 128)?;
        required(&p.room_prefix, 128)?;
        if !p.status.is_empty() {
            incident_status(&p.status)?;
        }
        if p.labels.len() > 50
            || p.labels.iter().any(|l| {
                l.label.trim().is_empty()
                    || l.label.len() > 256
                    || l.key.len() > 128
                    || l.description.len() > 1024
                    || l.color_hex.len() > 16
            })
            || p.attach_caption.len() > 512
            || p.attach_url.len() > 2048
        {
            return Err(invalid("incident labels or attachment exceed limits"));
        }
        if !p.attach_url.is_empty() {
            let u = reqwest::Url::parse(&p.attach_url)
                .map_err(|_| invalid("invalid attachment URL"))?;
            if !matches!(u.scheme(), "http" | "https")
                || u.host_str().is_none()
                || !u.username().is_empty()
                || u.password().is_some()
            {
                return Err(invalid(
                    "attachment must be an HTTP(S) URL without credentials",
                ));
            }
        }
        let c = self.client(&p.account_id).await?;
        let fields = prepare(&c, &p.custom_fields).await?;
        let mut inc=incident(&rpc(&c,"IncidentsService.CreateIncident",json!({"title":p.title,"severity":p.severity,"roomPrefix":p.room_prefix,"isDrill":p.is_drill,"status":p.status,"attachCaption":p.attach_caption,"attachURL":p.attach_url,"labels":p.labels})).await?)?;
        let id = inc["incidentID"]
            .as_str()
            .ok_or(HandError::InvalidResponse)?
            .to_owned();
        if !fields.is_empty() {
            let mut applied = vec!["create".into()];
            if records(&c, &id, fields, &mut applied).await.is_err() {
                return Ok(incomplete(&id, applied));
            }
            match values(&c, &id).await {
                Ok(v) => inc["customFields"] = v,
                Err(_) => return Ok(incomplete(&id, applied)),
            }
        }
        Ok(inc)
    }
    pub async fn update_incident(&self, p: &IncidentUpdate) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        required(&p.incident_id, 256)?;
        if let Some(s) = &p.status {
            incident_status(s)?;
        }
        if let Some(s) = &p.title {
            required(s, 512)?;
        }
        if let Some(s) = &p.severity {
            required(s, 128)?;
        }
        if p.title.is_none()
            && p.status.is_none()
            && p.severity.is_none()
            && p.custom_fields.is_empty()
        {
            return Err(invalid("provide an incident field to update"));
        }
        let c = self.client(&p.account_id).await?;
        let fields = prepare(&c, &p.custom_fields).await?;
        let mut applied = Vec::new();
        let mut latest = None;
        for (key, method, value) in [
            ("status", "IncidentsService.UpdateStatus", &p.status),
            ("severity", "IncidentsService.UpdateSeverity", &p.severity),
            ("title", "IncidentsService.UpdateTitle", &p.title),
        ] {
            if let Some(value) = value {
                let mut body = json!({"incidentID":p.incident_id});
                body[key] = json!(value);
                match rpc(&c, method, body).await.and_then(|v| incident(&v)) {
                    Ok(v) => {
                        applied.push(key.to_owned());
                        latest = Some(v);
                    }
                    Err(_) => return Ok(incomplete(&p.incident_id, applied)),
                }
            }
        }
        if records(&c, &p.incident_id, fields, &mut applied)
            .await
            .is_err()
        {
            return Ok(incomplete(&p.incident_id, applied));
        }
        let mut inc = match latest {
            Some(v) => v,
            None => match rpc(
                &c,
                "IncidentsService.GetIncident",
                json!({"incidentID":p.incident_id}),
            )
            .await
            .and_then(|v| incident(&v))
            {
                Ok(v) => v,
                Err(_) => return Ok(incomplete(&p.incident_id, applied)),
            },
        };
        if !p.custom_fields.is_empty() {
            match values(&c, &p.incident_id).await {
                Ok(v) => inc["customFields"] = v,
                Err(_) => return Ok(incomplete(&p.incident_id, applied)),
            }
        }
        Ok(inc)
    }
    pub async fn add_activity_to_incident(&self, p: &IncidentActivity) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        required(&p.incident_id, 256)?;
        required(&p.body, 16384)?;
        if p.event_time
            .as_ref()
            .is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).is_err())
        {
            return Err(invalid("eventTime must be RFC3339"));
        }
        let c = self.client(&p.account_id).await?;
        let v=rpc(&c,"ActivityService.AddActivity",json!({"incidentID":p.incident_id,"activityKind":"userNote","body":p.body,"eventTime":p.event_time.as_deref().unwrap_or("")})).await?;
        v.get("activityItem")
            .cloned()
            .ok_or(HandError::InvalidResponse)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn custom_fields() {
        let f =
            json!({"type":"multi-select","selectoptions":[{"uuid":"x","label":"A","value":"a"}]});
        assert_eq!(encode(&f, &["A".into()]).unwrap(), r#"["x"]"#);
        assert_eq!(decode(&f, r#"["x"]"#), json!(["A"]));
        assert!(encode(&f, &["bad".into()]).is_err());
    }
}
