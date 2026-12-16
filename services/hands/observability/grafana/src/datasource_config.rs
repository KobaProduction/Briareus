//! Schema-driven adaptation of upstream tools/datasources.go and datasource_schemas.
//! Schema data originates from pinned grafana/mcp-grafana v2.5.0 (Apache-2.0).
use crate::grafana::{GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp};
use reqwest::{Method, Url};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::OnceLock};

static SCHEMAS: OnceLock<Vec<Schema>> = OnceLock::new();
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Schema {
    plugin_type: String,
    plugin_name: String,
    doc_url: Option<String>,
    fields: Vec<Field>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Field {
    id: String,
    key: String,
    label: String,
    description: Option<String>,
    value_type: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    section: String,
    #[serde(default)]
    required: bool,
    default_value: Option<Value>,
    #[serde(default)]
    semantic_type: String,
    #[serde(default)]
    lifecycle: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    depends_on: String,
    #[serde(default)]
    validations: Vec<Value>,
    ui: Option<Value>,
}
fn schema(kind: &str) -> Result<Option<&'static Schema>, HandError> {
    uid(kind)?;
    let schemas = SCHEMAS.get_or_init(|| {
        serde_json::from_str(include_str!("datasource_schemas.json"))
            .expect("pinned datasource schema bundle")
    });
    Ok(schemas.iter().find(|s| s.plugin_type == kind))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum DatasourceMode {
    Create,
    Update,
}

const CREDENTIAL_KEY_MARKERS: &[&str] = &[
    "password",
    "secret",
    "token",
    "credential",
    "username",
    "dbuser",
    "kerberosuser",
    "edgeauthuser",
    "privatekey",
    "sslkey",
    "keytab",
    "httpheader",
    "oauthpassthru",
    "forwardgrafanaheaders",
    "withcredentials",
];

impl Field {
    fn input_key(&self) -> String {
        if self.section.is_empty() {
            self.key.clone()
        } else {
            format!("{}.{}", self.section, self.key)
        }
    }
    fn allowed_target(&self) -> bool {
        matches!(self.target.as_str(), "root" | "jsonData")
    }

    fn allowed_value_type(&self) -> bool {
        matches!(self.value_type.as_str(), "string" | "boolean" | "number")
    }

    fn credential_semantic(&self) -> bool {
        matches!(self.semantic_type.as_str(), "token" | "password")
    }

    fn credential_key(&self) -> bool {
        let key = self.key.to_ascii_lowercase();
        CREDENTIAL_KEY_MARKERS
            .iter()
            .any(|needle| key.contains(needle))
    }

    fn writable(&self) -> bool {
        self.kind != "virtual"
            && self.allowed_target()
            && self.allowed_value_type()
            && !self.credential_semantic()
            && !matches!(
                self.id.as_str(),
                "root.basicAuthUser" | "root.user" | "jsonData.user" | "jsonData.username"
            )
            && !self.credential_key()
    }
    fn guidance(&self, mode: DatasourceMode) -> Value {
        let mut value = json!({
            "key":self.input_key(),
            "label":self.label,
            "description":self.description,
            "required":self.required && mode == DatasourceMode::Create,
            "type":self.value_type
        });
        if let Some(default) = &self.default_value {
            value["default"] = default.clone();
        }
        if let Some(options) = self.allowed() {
            value["allowedValues"] = json!(options);
        }
        value
    }
    fn allowed(&self) -> Option<Vec<Value>> {
        let options = self
            .ui
            .as_ref()
            .and_then(|u| u["options"].as_array())
            .map(|r| {
                r.iter()
                    .filter_map(|v| v.get("value").cloned())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());
        options.or_else(|| {
            self.validations
                .iter()
                .find(|v| v["type"] == "allowedValues")
                .and_then(|v| v["values"].as_array().cloned())
        })
    }
    fn validate(&self, v: &Value) -> Result<(), HandError> {
        let type_ok = match self.value_type.as_str() {
            "string" => v.as_str().is_some_and(|s| s.len() <= 16384),
            "number" => v.is_number(),
            "boolean" => v.is_boolean(),
            _ => false,
        };
        if !type_ok || self.allowed().is_some_and(|a| !a.contains(v)) {
            return Err(invalid("invalid datasource field type or allowed value"));
        }
        if self.semantic_type == "url" {
            validate_url(v.as_str().ok_or_else(|| invalid("URL must be a string"))?)?;
        }
        Ok(())
    }
}
fn validate_url(s: &str) -> Result<(), HandError> {
    let u = Url::parse(s).map_err(|_| invalid("invalid datasource URL"))?;
    if !matches!(u.scheme(), "http" | "https")
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(invalid(
            "datasource URL must be HTTP(S), without credentials, query or fragment",
        ));
    }
    Ok(())
}
fn default_datasource_fields(mode: DatasourceMode) -> Vec<Value> {
    let mut fields = vec![
        json!({"key":"isDefault","label":"Default datasource","type":"boolean","required":false}),
    ];
    if mode == DatasourceMode::Create {
        fields.push(json!({"key":"uid","label":"Custom UID","type":"string","required":false}));
    }
    fields
}

fn append_schema_guidance(fields: &mut Vec<Value>, schema: &Schema, mode: DatasourceMode) {
    fields.extend(
        schema
            .fields
            .iter()
            .filter(|field| {
                field.writable()
                    && field.lifecycle != "experimental"
                    && (field.depends_on.is_empty() || field.required)
            })
            .map(|field| field.guidance(mode)),
    );
}

fn guidance(schema: Option<&Schema>, kind: &str, mode: DatasourceMode) -> Value {
    let mut fields = default_datasource_fields(mode);
    if let Some(schema) = schema {
        append_schema_guidance(&mut fields, schema, mode);
    }
    json!({
        "phase":"schema",
        "type":kind,
        "plugin_name":schema.map(|item|item.plugin_name.as_str()).unwrap_or(kind),
        "doc_url":schema.and_then(|item|item.doc_url.as_deref()),
        "fields":fields,
        "message":"Review schema with user, then set schemaReviewed and confirm. Configure credentials in Grafana UI. Unknown plugin types accept only safe top-level fields."
    })
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateDatasource {
    #[serde(rename = "account_id")]
    pub account_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: Option<String>,
    pub url: Option<String>,
    pub access: Option<String>,
    pub database: Option<String>,
    pub basic_auth: Option<bool>,
    pub with_credentials: Option<bool>,
    pub is_default: Option<bool>,
    #[serde(default)]
    pub fields: BTreeMap<String, Value>,
    #[serde(default)]
    pub schema_reviewed: bool,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateDatasource {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub uid: String,
    pub name: Option<String>,
    pub url: Option<String>,
    pub access: Option<String>,
    pub database: Option<String>,
    pub basic_auth: Option<bool>,
    pub is_default: Option<bool>,
    #[serde(default)]
    pub fields: BTreeMap<String, Value>,
    #[serde(default)]
    pub schema_reviewed: bool,
    #[serde(default)]
    pub confirm: bool,
}
fn validate_datasource_name(value: &Value) -> Result<(), HandError> {
    if value
        .as_str()
        .is_none_or(|text| text.trim().is_empty() || text.len() > 256)
    {
        return Err(invalid("invalid datasource name or database"));
    }
    Ok(())
}

fn validate_datasource_access(value: &Value) -> Result<(), HandError> {
    if matches!(value.as_str(), Some("proxy" | "direct")) {
        Ok(())
    } else {
        Err(invalid("invalid datasource access"))
    }
}

fn validate_datasource_boolean(value: &Value) -> Result<(), HandError> {
    if value.is_boolean() {
        Ok(())
    } else {
        Err(invalid("boolean field required"))
    }
}

fn validate_credential_forwarding(value: &Value) -> Result<(), HandError> {
    if value.as_bool() == Some(false) {
        Ok(())
    } else {
        Err(invalid(
            "credential forwarding must be configured in Grafana UI",
        ))
    }
}

fn validate_root_value(key: &str, value: &Value) -> Result<(), HandError> {
    match key {
        "name" | "database" => validate_datasource_name(value),
        "url" => validate_url(
            value
                .as_str()
                .ok_or_else(|| invalid("URL must be a string"))?,
        ),
        "access" => validate_datasource_access(value),
        "uid" => uid(value
            .as_str()
            .ok_or_else(|| invalid("UID must be a string"))?),
        "basicAuth" | "isDefault" => validate_datasource_boolean(value),
        "withCredentials" => validate_credential_forwarding(value),
        _ => Err(invalid("unsupported datasource root field")),
    }
}

fn put_root(body: &mut Value, key: &str, value: Value) -> Result<(), HandError> {
    validate_root_value(key, &value)?;
    body[key] = value;
    Ok(())
}
fn apply_schema_value(body: &mut Value, field: &Field, value: &Value) -> Result<(), HandError> {
    if field.target == "root" {
        return put_root(body, &field.key, value.clone());
    }
    if field.section.is_empty() {
        body["jsonData"][&field.key] = value.clone();
        return Ok(());
    }
    let section = body["jsonData"]
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)?
        .entry(field.section.clone())
        .or_insert_with(|| json!({}));
    section
        .as_object_mut()
        .ok_or_else(|| invalid("existing datasource section is not an object"))?
        .insert(field.key.clone(), value.clone());
    Ok(())
}

fn schema_field<'a>(schema: Option<&'a Schema>, key: &str) -> Result<&'a Field, HandError> {
    schema
        .and_then(|schema| {
            schema
                .fields
                .iter()
                .find(|field| field.input_key() == key && field.writable())
        })
        .ok_or_else(|| invalid("unknown, unsupported or credential-related datasource field"))
}

fn apply_datasource_field(
    body: &mut Value,
    schema: Option<&Schema>,
    key: &str,
    value: &Value,
    mode: DatasourceMode,
) -> Result<(), HandError> {
    if key == "isDefault" || (mode == DatasourceMode::Create && key == "uid") {
        return put_root(body, key, value.clone());
    }
    let field = schema_field(schema, key)?;
    field.validate(value)?;
    apply_schema_value(body, field, value)
}

fn apply_fields(
    body: &mut Value,
    schema: Option<&Schema>,
    fields: &BTreeMap<String, Value>,
    mode: DatasourceMode,
) -> Result<(), HandError> {
    if fields.len() > 128 {
        return Err(invalid("too many datasource fields"));
    }
    for (key, value) in fields {
        apply_datasource_field(body, schema, key, value, mode)?;
    }
    Ok(())
}
fn overlay(body: &mut Value, values: &[(&str, Option<Value>)]) -> Result<(), HandError> {
    for (key, value) in values {
        if let Some(value) = value {
            put_root(body, key, value.clone())?;
        }
    }
    Ok(())
}
fn has_credentials(current: &Value) -> bool {
    current["secureJsonData"]
        .as_object()
        .is_some_and(|v| !v.is_empty())
        || current["secureJsonFields"]
            .as_object()
            .is_some_and(|m| m.values().any(|v| v.as_bool() != Some(false)))
        || ["basicAuth", "withCredentials"]
            .iter()
            .any(|k| current[*k].as_bool() == Some(true))
        || ["oauthPassThru", "tlsAuth", "sigV4Auth", "oauthEnabled"]
            .iter()
            .any(|k| current["jsonData"][*k].as_bool() == Some(true))
        || ["user", "basicAuthUser"]
            .iter()
            .any(|k| current[*k].as_str().is_some_and(|v| !v.is_empty()))
}
fn safe_result(v: &Value, id: Option<&str>) -> Value {
    json!({"phase":"saved","id":v["id"].as_u64().or_else(||v["datasource"]["id"].as_u64()),"uid":id.or_else(||v["datasource"]["uid"].as_str()).or_else(||v["uid"].as_str()),"name":v["name"].as_str().or_else(||v["datasource"]["name"].as_str())})
}
async fn health(client: &JsonHttp, id: &str) -> Value {
    match client
        .json(
            Method::GET,
            &["api", "datasources", "uid", id, "health"],
            &[],
            None,
        )
        .await
    {
        Ok(v) => {
            json!({"uid":id,"status":match v["status"].as_str(){Some("OK")=>"OK",Some("ERROR")=>"ERROR",_=>"UNKNOWN"}})
        }
        Err(_) => json!({"uid":id,"status":"UNKNOWN"}),
    }
}
const DATASOURCE_UPDATE_FIELDS: [&str; 12] = [
    "name",
    "type",
    "access",
    "url",
    "user",
    "database",
    "basicAuth",
    "basicAuthUser",
    "withCredentials",
    "isDefault",
    "jsonData",
    "version",
];

fn validate_datasource_identity(current: &Value, uid: &str) -> Result<(), HandError> {
    if current["uid"].as_str() != Some(uid)
        || current["readOnly"].as_bool() == Some(true)
        || current["version"].as_u64().is_none()
    {
        return Err(invalid(
            "datasource identity, writable status or version unavailable",
        ));
    }
    Ok(())
}

fn current_datasource_update(current: &Value) -> Result<Value, HandError> {
    let mut body = json!({"jsonData":{}});
    for key in DATASOURCE_UPDATE_FIELDS {
        if let Some(value) = current.get(key) {
            body[key] = value.clone();
        }
    }
    if body["jsonData"].is_null() {
        body["jsonData"] = json!({});
    }
    if !body["jsonData"].is_object() {
        return Err(HandError::InvalidResponse);
    }
    Ok(body)
}

fn update_datasource_overrides(input: &UpdateDatasource) -> Vec<(&'static str, Option<Value>)> {
    vec![
        ("name", input.name.as_ref().map(|value| json!(value))),
        ("url", input.url.as_ref().map(|value| json!(value))),
        ("access", input.access.as_ref().map(|value| json!(value))),
        (
            "database",
            input.database.as_ref().map(|value| json!(value)),
        ),
        ("basicAuth", input.basic_auth.map(|value| json!(value))),
        ("isDefault", input.is_default.map(|value| json!(value))),
    ]
}

fn apply_datasource_update(
    body: &mut Value,
    input: &UpdateDatasource,
    schema: Option<&Schema>,
) -> Result<(), HandError> {
    let overrides = update_datasource_overrides(input);
    overlay(body, &overrides)?;
    apply_fields(body, schema, &input.fields, DatasourceMode::Update)
}

fn validate_credential_boundary(current: &Value, body: &Value) -> Result<(), HandError> {
    let changed = body["url"] != current["url"]
        || body["access"] != current["access"]
        || body["jsonData"] != current["jsonData"]
        || body["basicAuth"] != current["basicAuth"];
    if has_credentials(current) && changed {
        return Err(invalid(
            "credential-bearing datasource connection settings must be edited in Grafana UI",
        ));
    }
    Ok(())
}

fn datasource_schema(current: &Value) -> Result<(&str, Option<&'static Schema>), HandError> {
    let kind = current["type"].as_str().ok_or(HandError::InvalidResponse)?;
    Ok((kind, schema(kind)?))
}

fn build_datasource_update(
    current: &Value,
    input: &UpdateDatasource,
    schema: Option<&Schema>,
) -> Result<Value, HandError> {
    validate_datasource_identity(current, &input.uid)?;
    let mut body = current_datasource_update(current)?;
    apply_datasource_update(&mut body, input, schema)?;
    validate_credential_boundary(current, &body)?;
    Ok(body)
}

async fn send_datasource_update(
    client: &JsonHttp,
    uid: &str,
    body: &Value,
) -> Result<Value, HandError> {
    client
        .json(
            Method::PUT,
            &["api", "datasources", "uid", uid],
            &[],
            Some(body),
        )
        .await
}

async fn finish_datasource_update(client: &JsonHttp, uid: &str, response: &Value) -> Value {
    let mut result = safe_result(response, Some(uid));
    result["health"] = health(client, uid).await;
    result
}

impl<D: AccountDirectory> GrafanaApi<D> {
    fn validate_required_datasource_fields(body: &Value, schema: &Schema) -> Result<(), HandError> {
        for field in schema
            .fields
            .iter()
            .filter(|field| field.writable() && field.required && field.depends_on.is_empty())
        {
            let value = if field.target == "root" {
                &body[&field.key]
            } else if field.section.is_empty() {
                &body["jsonData"][&field.key]
            } else {
                &body["jsonData"][&field.section][&field.key]
            };
            if value.is_null() || value.as_str() == Some("") {
                return Err(invalid("required datasource field missing"));
            }
        }
        Ok(())
    }

    fn create_datasource_overrides(input: &CreateDatasource) -> Vec<(&'static str, Option<Value>)> {
        vec![
            ("name", input.name.as_ref().map(|value| json!(value))),
            ("url", input.url.as_ref().map(|value| json!(value))),
            ("access", input.access.as_ref().map(|value| json!(value))),
            (
                "database",
                input.database.as_ref().map(|value| json!(value)),
            ),
            ("basicAuth", input.basic_auth.map(|value| json!(value))),
            (
                "withCredentials",
                input.with_credentials.map(|value| json!(value)),
            ),
            ("isDefault", input.is_default.map(|value| json!(value))),
        ]
    }

    fn create_datasource_body(
        input: &CreateDatasource,
        schema: Option<&Schema>,
    ) -> Result<Value, HandError> {
        let mut body = json!({"type":input.kind,"access":"proxy","jsonData":{}});
        let overrides = Self::create_datasource_overrides(input);
        overlay(&mut body, &overrides)?;
        apply_fields(&mut body, schema, &input.fields, DatasourceMode::Create)?;
        if let Some(schema) = schema {
            Self::validate_required_datasource_fields(&body, schema)?;
        }
        Ok(body)
    }

    async fn finish_datasource_create(client: &JsonHttp, response: &Value) -> Value {
        let mut result = safe_result(response, None);
        if let Some(id) = result["uid"]
            .as_str()
            .map(str::to_owned)
            .filter(|id| uid(id).is_ok())
        {
            result["health"] = health(client, &id).await;
        }
        result
    }

    pub async fn create_datasource(&self, input: &CreateDatasource) -> Result<Value, HandError> {
        let schema = schema(&input.kind)?;
        let client = self.client(&input.account_id).await?;
        if !input.schema_reviewed || input.name.is_none() {
            return Ok(guidance(schema, &input.kind, DatasourceMode::Create));
        }
        self.authorize_write(input.confirm)?;
        let body = Self::create_datasource_body(input, schema)?;
        let response = client
            .json(Method::POST, &["api", "datasources"], &[], Some(&body))
            .await?;
        Ok(Self::finish_datasource_create(&client, &response).await)
    }

    async fn current_datasource_for_update(
        &self,
        input: &UpdateDatasource,
    ) -> Result<(std::sync::Arc<JsonHttp>, Value), HandError> {
        uid(&input.uid)?;
        let client = self.client(&input.account_id).await?;
        let current = client
            .json(
                Method::GET,
                &["api", "datasources", "uid", &input.uid],
                &[],
                None,
            )
            .await?;
        Ok((client, current))
    }

    pub async fn update_datasource(&self, input: &UpdateDatasource) -> Result<Value, HandError> {
        let (client, current) = self.current_datasource_for_update(input).await?;
        let (kind, schema) = datasource_schema(&current)?;
        if !input.schema_reviewed {
            return Ok(guidance(schema, kind, DatasourceMode::Update));
        }
        self.authorize_write(input.confirm)?;
        let body = build_datasource_update(&current, input, schema)?;
        let response = send_datasource_update(&client, &input.uid, &body).await?;
        Ok(finish_datasource_update(&client, &input.uid, &response).await)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn assert_allowed_schema_field(schema: &Schema) {
        let mut body = json!({"jsonData":{}});
        apply_fields(
            &mut body,
            Some(schema),
            &BTreeMap::from([("httpMethod".into(), json!("POST"))]),
            DatasourceMode::Create,
        )
        .unwrap();
        assert_eq!(body["jsonData"]["httpMethod"], "POST");
    }

    fn assert_secret_field_rejected(schema: &Schema) {
        let mut body = json!({"jsonData":{}});
        assert!(
            apply_fields(
                &mut body,
                Some(schema),
                &BTreeMap::from([("basicAuthPassword".into(), json!("secret"))]),
                DatasourceMode::Create,
            )
            .is_err()
        );
    }

    #[test]
    fn schema_bundle_and_secret_boundary() {
        let schema = schema("prometheus").unwrap().unwrap();
        assert_eq!(SCHEMAS.get().unwrap().len(), 63);
        assert_allowed_schema_field(schema);
        assert_secret_field_rejected(schema);
        assert!(validate_url("https://user:pass@example.com").is_err());
        assert!(validate_url("http://prometheus:9090").is_ok());
    }

    fn datasource_update_input() -> UpdateDatasource {
        UpdateDatasource {
            account_id: "grafana".into(),
            uid: "prom".into(),
            name: Some("Renamed".into()),
            url: None,
            access: None,
            database: None,
            basic_auth: None,
            is_default: None,
            fields: BTreeMap::new(),
            schema_reviewed: true,
            confirm: true,
        }
    }

    fn current_prometheus_datasource() -> Value {
        json!({
            "uid":"prom",
            "type":"prometheus",
            "version":4,
            "readOnly":false,
            "name":"Prometheus",
            "access":"proxy",
            "url":"http://prometheus:9090",
            "user":"",
            "database":"",
            "basicAuth":false,
            "basicAuthUser":"",
            "withCredentials":false,
            "isDefault":false,
            "jsonData":{"httpMethod":"POST"}
        })
    }

    #[test]
    fn datasource_mode_limits_custom_uid_to_create() {
        let fields = BTreeMap::from([("uid".into(), json!("custom"))]);
        let mut create_body = json!({"jsonData":{}});
        apply_fields(&mut create_body, None, &fields, DatasourceMode::Create).unwrap();
        assert_eq!(create_body["uid"], "custom");

        let mut update_body = json!({"jsonData":{}});
        assert!(apply_fields(&mut update_body, None, &fields, DatasourceMode::Update,).is_err());
    }

    #[test]
    fn datasource_guidance_exposes_custom_uid_only_for_create() {
        let schema = schema("prometheus").unwrap();
        let create = guidance(schema, "prometheus", DatasourceMode::Create);
        let update = guidance(schema, "prometheus", DatasourceMode::Update);
        assert!(
            create["fields"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field["key"] == "uid")
        );
        assert!(
            !update["fields"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field["key"] == "uid")
        );
    }

    #[test]
    fn datasource_update_preserves_version_and_existing_settings() {
        let current = current_prometheus_datasource();
        let input = datasource_update_input();
        let (_, schema) = datasource_schema(&current).unwrap();
        let body = build_datasource_update(&current, &input, schema).unwrap();
        assert_eq!(body["version"], 4);
        assert_eq!(body["type"], "prometheus");
        assert_eq!(body["url"], "http://prometheus:9090");
        assert_eq!(body["jsonData"]["httpMethod"], "POST");
        assert_eq!(body["name"], "Renamed");
        assert!(body.get("secureJsonData").is_none());
        assert!(body.get("secureJsonFields").is_none());
    }

    #[test]
    fn credential_bearing_datasource_rejects_connection_changes() {
        let mut current = current_prometheus_datasource();
        current["secureJsonFields"] = json!({"basicAuthPassword":true});
        let mut input = datasource_update_input();
        input.url = Some("http://different:9090".into());
        let (_, schema) = datasource_schema(&current).unwrap();
        assert!(build_datasource_update(&current, &input, schema).is_err());

        input.url = None;
        assert!(build_datasource_update(&current, &input, schema).is_ok());
    }
}
