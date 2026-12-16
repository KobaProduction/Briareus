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
const INCIDENT_FIELD_PROJECTION: &[&str] = &[
    "uuid",
    "name",
    "type",
    "description",
    "required",
    "archived",
];

fn field_projection(f: &Value) -> Value {
    let mut v = project(f, INCIDENT_FIELD_PROJECTION);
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
fn validate_custom_field_input(input: &FieldInput) -> Result<(), HandError> {
    required(&input.field, 512)?;
    if input.values.len() > 50 || input.values.iter().any(|value| value.len() > 8192) {
        return Err(invalid("custom field values exceed limits"));
    }
    Ok(())
}

fn find_custom_field<'a>(definitions: &'a [Value], name: &str) -> Result<&'a Value, HandError> {
    definitions
        .iter()
        .find(|field| field["uuid"].as_str() == Some(name))
        .or_else(|| {
            definitions.iter().find(|field| {
                ["name", "slug"].iter().any(|key| {
                    field[*key]
                        .as_str()
                        .is_some_and(|value| value.eq_ignore_ascii_case(name))
                })
            })
        })
        .ok_or_else(|| invalid("unknown incident custom field"))
}

fn custom_field_id(field: &Value) -> Result<String, HandError> {
    if field["archived"] == true || field["immutable"] == true {
        return Err(invalid("archived or immutable incident field"));
    }
    field["uuid"]
        .as_str()
        .map(str::to_owned)
        .ok_or(HandError::InvalidResponse)
}

fn filter_incident_assignments(incident: &mut serde_json::Map<String, Value>) {
    if let Some(assignments) = incident
        .get_mut("incidentMembership")
        .and_then(|value| value.get_mut("assignments"))
        .and_then(Value::as_array_mut)
    {
        assignments.retain(|assignment| {
            assignment["roleID"].as_i64().unwrap_or(0) != 0
                || assignment["user"]["userID"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
        });
    }
}

fn validate_custom_field_batch(inputs: &[FieldInput]) -> Result<(), HandError> {
    if inputs.len() > 50 {
        return Err(invalid("too many incident custom fields"));
    }
    for input in inputs {
        validate_custom_field_input(input)?;
    }
    Ok(())
}

fn prepare_custom_field(
    input: &FieldInput,
    definitions: &[Value],
    seen: &mut BTreeSet<String>,
) -> Result<(String, String), HandError> {
    let field = find_custom_field(definitions, &input.field)?;
    let id = custom_field_id(field)?;
    if !seen.insert(id.clone()) {
        return Err(invalid("duplicate incident custom field"));
    }
    Ok((id, encode(field, &input.values)?))
}

async fn prepare(
    client: &JsonHttp,
    inputs: &[FieldInput],
) -> Result<Vec<(String, String)>, HandError> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    validate_custom_field_batch(inputs)?;
    let definitions = definitions(client).await?;
    let mut seen = BTreeSet::new();
    inputs
        .iter()
        .map(|input| prepare_custom_field(input, &definitions, &mut seen))
        .collect()
}
fn incident_option_label(f: &Value, id: &str) -> String {
    f["selectoptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["uuid"].as_str() == Some(id))
        .and_then(|o| o["label"].as_str())
        .unwrap_or(id)
        .to_owned()
}

fn decode(f: &Value, raw: &str) -> Value {
    let label = |id: &str| incident_option_label(f, id);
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
fn incident(value: &Value) -> Result<Value, HandError> {
    let mut incident = value["incident"]
        .as_object()
        .cloned()
        .ok_or(HandError::InvalidResponse)?;
    if incident
        .get("incidentID")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(HandError::InvalidResponse);
    }
    incident.remove("fieldValues");
    filter_incident_assignments(&mut incident);
    Ok(Value::Object(incident))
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
fn validate_incident_labels(labels: &[Label]) -> Result<(), HandError> {
    if labels.len() > 50
        || labels.iter().any(|label| {
            label.label.trim().is_empty()
                || label.label.len() > 256
                || label.key.len() > 128
                || label.description.len() > 1024
                || label.color_hex.len() > 16
        })
    {
        return Err(invalid("incident labels or attachment exceed limits"));
    }
    Ok(())
}

fn validate_attachment_url(value: &str) -> Result<(), HandError> {
    if value.is_empty() {
        return Ok(());
    }
    let url = reqwest::Url::parse(value).map_err(|_| invalid("invalid attachment URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid(
            "attachment must be an HTTP(S) URL without credentials",
        ));
    }
    Ok(())
}

fn validate_incident_create(input: &IncidentCreate) -> Result<(), HandError> {
    required(&input.title, 512)?;
    required(&input.severity, 128)?;
    required(&input.room_prefix, 128)?;
    if !input.status.is_empty() {
        incident_status(&input.status)?;
    }
    validate_incident_labels(&input.labels)?;
    if input.attach_caption.len() > 512 || input.attach_url.len() > 2048 {
        return Err(invalid("incident labels or attachment exceed limits"));
    }
    validate_attachment_url(&input.attach_url)
}

fn validate_incident_update(input: &IncidentUpdate) -> Result<(), HandError> {
    required(&input.incident_id, 256)?;
    if let Some(status) = &input.status {
        incident_status(status)?;
    }
    if let Some(title) = &input.title {
        required(title, 512)?;
    }
    if let Some(severity) = &input.severity {
        required(severity, 128)?;
    }
    if input.title.is_none()
        && input.status.is_none()
        && input.severity.is_none()
        && input.custom_fields.is_empty()
    {
        return Err(invalid("provide an incident field to update"));
    }
    Ok(())
}

fn incident_create_payload(input: &IncidentCreate) -> Value {
    json!({
        "title":input.title, "severity":input.severity,
        "roomPrefix":input.room_prefix, "isDrill":input.is_drill,
        "status":input.status, "attachCaption":input.attach_caption,
        "attachURL":input.attach_url, "labels":input.labels,
    })
}

async fn finish_created_incident(
    client: &JsonHttp,
    id: &str,
    fields: Vec<(String, String)>,
    mut incident: Value,
) -> Value {
    if fields.is_empty() {
        return incident;
    }
    let mut applied = vec!["create".into()];
    if records(client, id, fields, &mut applied).await.is_err() {
        return incomplete(id, applied);
    }
    match values(client, id).await {
        Ok(fields) => incident["customFields"] = fields,
        Err(_) => return incomplete(id, applied),
    }
    incident
}

struct ScalarIncidentUpdate<'a> {
    key: &'static str,
    method: &'static str,
    value: Option<&'a str>,
}

async fn apply_scalar_incident_field(
    client: &JsonHttp,
    input: &IncidentUpdate,
    update: &ScalarIncidentUpdate<'_>,
) -> Result<Option<Value>, HandError> {
    let Some(value) = update.value else {
        return Ok(None);
    };
    let mut body = json!({"incidentID":input.incident_id});
    body[update.key] = json!(value);
    let updated = incident(&rpc(client, update.method, body).await?)?;
    Ok(Some(updated))
}

fn scalar_incident_updates(input: &IncidentUpdate) -> [ScalarIncidentUpdate<'_>; 3] {
    [
        ScalarIncidentUpdate {
            key: "status",
            method: "IncidentsService.UpdateStatus",
            value: input.status.as_deref(),
        },
        ScalarIncidentUpdate {
            key: "severity",
            method: "IncidentsService.UpdateSeverity",
            value: input.severity.as_deref(),
        },
        ScalarIncidentUpdate {
            key: "title",
            method: "IncidentsService.UpdateTitle",
            value: input.title.as_deref(),
        },
    ]
}

async fn update_scalar_incident_fields(
    client: &JsonHttp,
    input: &IncidentUpdate,
    applied: &mut Vec<String>,
) -> Result<Option<Value>, HandError> {
    let mut latest = None;
    for update in scalar_incident_updates(input) {
        if let Some(updated) = apply_scalar_incident_field(client, input, &update).await? {
            applied.push(update.key.to_owned());
            latest = Some(updated);
        }
    }
    Ok(latest)
}

async fn resolve_updated_incident(
    client: &JsonHttp,
    id: &str,
    latest: Option<Value>,
) -> Result<Value, HandError> {
    match latest {
        Some(incident) => Ok(incident),
        None => incident(
            &rpc(
                client,
                "IncidentsService.GetIncident",
                json!({"incidentID":id}),
            )
            .await?,
        ),
    }
}

async fn refresh_incident_custom_fields(
    client: &JsonHttp,
    id: &str,
    mut incident: Value,
    requested: bool,
) -> Result<Value, HandError> {
    if requested {
        incident["customFields"] = values(client, id).await?;
    }
    Ok(incident)
}

async fn apply_incident_update_fields(
    client: &JsonHttp,
    input: &IncidentUpdate,
    fields: Vec<(String, String)>,
    applied: &mut Vec<String>,
) -> Result<Option<Value>, Vec<String>> {
    let latest = update_scalar_incident_fields(client, input, applied)
        .await
        .map_err(|_| applied.clone())?;
    if records(client, &input.incident_id, fields, applied)
        .await
        .is_err()
    {
        return Err(applied.clone());
    }
    Ok(latest)
}

async fn finish_incident_update(
    client: &JsonHttp,
    input: &IncidentUpdate,
    latest: Option<Value>,
    applied: Vec<String>,
) -> Result<Value, Vec<String>> {
    let current = resolve_updated_incident(client, &input.incident_id, latest)
        .await
        .map_err(|_| applied.clone())?;
    refresh_incident_custom_fields(
        client,
        &input.incident_id,
        current,
        !input.custom_fields.is_empty(),
    )
    .await
    .map_err(|_| applied)
}

async fn apply_incident_update(
    client: &JsonHttp,
    input: &IncidentUpdate,
    fields: Vec<(String, String)>,
) -> Result<Value, Vec<String>> {
    let mut applied = Vec::new();
    let latest = apply_incident_update_fields(client, input, fields, &mut applied).await?;
    finish_incident_update(client, input, latest, applied).await
}

fn incomplete(id: &str, applied: Vec<String>) -> Value {
    json!({"incidentID":id,"applied":applied,"complete":false,"warning":"One or more follow-up calls failed. Re-read the incident before retrying; do not retry create."})
}
impl<D: AccountDirectory> GrafanaApi<D> {
    fn incident_filters(input: &IncidentList) -> Result<Vec<String>, HandError> {
        let mut filters = Vec::new();
        if !input.drill {
            filters.push("isdrill:false".to_owned());
        }
        if let Some(status) = &input.status {
            incident_status(status)?;
            filters.push(format!("status:{status}"));
        }
        Ok(filters)
    }

    fn incident_field_map(definitions: &[Value]) -> BTreeMap<&str, &Value> {
        definitions
            .iter()
            .filter_map(|field| field["uuid"].as_str().map(|id| (id, field)))
            .collect()
    }

    fn incident_preview_custom_fields(
        preview: &Value,
        fields: &BTreeMap<&str, &Value>,
    ) -> Option<Value> {
        if fields.is_empty() {
            return None;
        }
        Some(json!(
            preview["fieldValues"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|value| {
                    fields
                        .get(value["fieldUUID"].as_str()?)
                        .map(|field| resolved(field, value["value"].as_str().unwrap_or("")))
                })
                .collect::<Vec<_>>()
        ))
    }

    fn incident_preview(preview: &Value, fields: &BTreeMap<&str, &Value>) -> Value {
        let mut row = project(
            preview,
            &[
                "title",
                "status",
                "createdTime",
                "modifiedTime",
                "incidentStart",
                "isDrill",
            ],
        );
        row["incidentId"] = preview["incidentID"].clone();
        row["severity"] = preview["severityLabel"].clone();
        if let Some(custom_fields) = Self::incident_preview_custom_fields(preview, fields) {
            row["customFields"] = custom_fields;
        }
        row
    }

    fn incident_list_response(
        response: &Value,
        limit: u32,
        fields: &BTreeMap<&str, &Value>,
    ) -> Result<Value, HandError> {
        let rows = response["incidentPreviews"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        let incidents = rows
            .iter()
            .take(limit as usize)
            .map(|preview| Self::incident_preview(preview, fields))
            .collect::<Vec<_>>();
        Ok(json!({
            "incidents":incidents,
            "hasMore":response["cursor"]["hasMore"] == true || rows.len() > limit as usize,
        }))
    }

    async fn query_incident_previews(
        client: &JsonHttp,
        filters: &[String],
        limit: u32,
        include_custom_fields: bool,
    ) -> Result<Value, HandError> {
        rpc(
            client,
            "IncidentsService.QueryIncidentPreviews",
            json!({
                "query":{"queryString":filters.join(" "),"orderDirection":"DESC","limit":limit},
                "includeCustomFieldValues":include_custom_fields,
            }),
        )
        .await
    }

    pub async fn list_incidents(&self, input: &IncidentList) -> Result<Value, HandError> {
        let limit = input.limit.unwrap_or(10);
        if !(1..=100).contains(&limit) {
            return Err(invalid("limit must be 1..100"));
        }
        let filters = Self::incident_filters(input)?;
        let client = self.client(&input.account_id).await?;
        let definitions = if input.include_custom_fields {
            definitions(&client).await?
        } else {
            Vec::new()
        };
        let fields = Self::incident_field_map(&definitions);
        let response =
            Self::query_incident_previews(&client, &filters, limit, input.include_custom_fields)
                .await?;
        Self::incident_list_response(&response, limit, &fields)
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
    pub async fn create_incident(&self, input: &IncidentCreate) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        validate_incident_create(input)?;
        let client = self.client(&input.account_id).await?;
        let fields = prepare(&client, &input.custom_fields).await?;
        let response = rpc(
            &client,
            "IncidentsService.CreateIncident",
            incident_create_payload(input),
        )
        .await?;
        let created = incident(&response)?;
        let id = created["incidentID"]
            .as_str()
            .ok_or(HandError::InvalidResponse)?
            .to_owned();
        Ok(finish_created_incident(&client, &id, fields, created).await)
    }
    pub async fn update_incident(&self, input: &IncidentUpdate) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        validate_incident_update(input)?;
        let client = self.client(&input.account_id).await?;
        let fields = prepare(&client, &input.custom_fields).await?;
        match apply_incident_update(&client, input, fields).await {
            Ok(updated) => Ok(updated),
            Err(applied) => Ok(incomplete(&input.incident_id, applied)),
        }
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

    fn incident_update() -> IncidentUpdate {
        IncidentUpdate {
            account_id: "grafana".into(),
            incident_id: "incident-1".into(),
            status: Some("active".into()),
            severity: Some("major".into()),
            title: Some("Updated".into()),
            custom_fields: Vec::new(),
            confirm: true,
        }
    }

    #[test]
    fn scalar_update_order_is_stable() {
        let keys = scalar_incident_updates(&incident_update()).map(|update| update.key);
        assert_eq!(keys, ["status", "severity", "title"]);
    }
}
