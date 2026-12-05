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
impl Field {
    fn input_key(&self) -> String {
        if self.section.is_empty() {
            self.key.clone()
        } else {
            format!("{}.{}", self.section, self.key)
        }
    }
    fn writable(&self) -> bool {
        if self.kind == "virtual"
            || !matches!(self.target.as_str(), "root" | "jsonData")
            || !matches!(self.value_type.as_str(), "string" | "boolean" | "number")
            || matches!(self.semantic_type.as_str(), "token" | "password")
            || matches!(
                self.id.as_str(),
                "root.basicAuthUser" | "root.user" | "jsonData.user" | "jsonData.username"
            )
        {
            return false;
        }
        // Additional Briareus boundary: no credential material or identity forwarding.
        let key = self.key.to_ascii_lowercase();
        ![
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
        ]
        .iter()
        .any(|s| key.contains(s))
    }
    fn guidance(&self, update: bool) -> Value {
        let mut v = json!({"key":self.input_key(),"label":self.label,"description":self.description,"required":self.required&&!update,"type":self.value_type});
        if let Some(default) = &self.default_value {
            v["default"] = default.clone();
        }
        if let Some(options) = self.allowed() {
            v["allowedValues"] = json!(options);
        }
        v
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
fn guidance(s: Option<&Schema>, kind: &str, update: bool) -> Value {
    let mut fields = vec![
        json!({"key":"isDefault","label":"Default datasource","type":"boolean","required":false}),
    ];
    if !update {
        fields.push(json!({"key":"uid","label":"Custom UID","type":"string","required":false}));
    }
    if let Some(s) = s {
        fields.extend(
            s.fields
                .iter()
                .filter(|f| {
                    f.writable()
                        && f.lifecycle != "experimental"
                        && (f.depends_on.is_empty() || f.required)
                })
                .map(|f| f.guidance(update)),
        );
    }
    json!({"phase":"schema","type":kind,"plugin_name":s.map(|s|s.plugin_name.as_str()).unwrap_or(kind),"doc_url":s.and_then(|s|s.doc_url.as_deref()),"fields":fields,"message":"Review schema with user, then set schemaReviewed and confirm. Configure credentials in Grafana UI. Unknown plugin types accept only safe top-level fields."})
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
fn put_root(body: &mut Value, key: &str, v: Value) -> Result<(), HandError> {
    match key {
        "name" | "database" => {
            if v.as_str()
                .is_none_or(|s| s.trim().is_empty() || s.len() > 256)
            {
                return Err(invalid("invalid datasource name or database"));
            }
        }
        "url" => {
            validate_url(v.as_str().ok_or_else(|| invalid("URL must be a string"))?)?;
        }
        "access" => {
            if !matches!(v.as_str(), Some("proxy" | "direct")) {
                return Err(invalid("invalid datasource access"));
            }
        }
        "uid" => {
            uid(v.as_str().ok_or_else(|| invalid("UID must be a string"))?)?;
        }
        "basicAuth" | "isDefault" => {
            if !v.is_boolean() {
                return Err(invalid("boolean field required"));
            }
        }
        "withCredentials" => {
            if v.as_bool() != Some(false) {
                return Err(invalid(
                    "credential forwarding must be configured in Grafana UI",
                ));
            }
        }
        _ => return Err(invalid("unsupported datasource root field")),
    }
    body[key] = v;
    Ok(())
}
fn apply_fields(
    body: &mut Value,
    s: Option<&Schema>,
    fields: &BTreeMap<String, Value>,
    update: bool,
) -> Result<(), HandError> {
    if fields.len() > 128 {
        return Err(invalid("too many datasource fields"));
    }
    for (key, value) in fields {
        if key == "isDefault" || (!update && key == "uid") {
            put_root(body, key, value.clone())?;
            continue;
        }
        let f = s
            .and_then(|s| {
                s.fields
                    .iter()
                    .find(|f| f.input_key() == *key && f.writable())
            })
            .ok_or_else(|| {
                invalid("unknown, unsupported or credential-related datasource field")
            })?;
        f.validate(value)?;
        if f.target == "root" {
            put_root(body, &f.key, value.clone())?;
        } else if f.section.is_empty() {
            body["jsonData"][&f.key] = value.clone();
        } else {
            let section = body["jsonData"]
                .as_object_mut()
                .ok_or(HandError::InvalidResponse)?
                .entry(f.section.clone())
                .or_insert_with(|| json!({}));
            section
                .as_object_mut()
                .ok_or_else(|| invalid("existing datasource section is not an object"))?
                .insert(f.key.clone(), value.clone());
        }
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
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn create_datasource(&self, p: &CreateDatasource) -> Result<Value, HandError> {
        let s = schema(&p.kind)?;
        let client = self.client(&p.account_id).await?;
        if !p.schema_reviewed || p.name.is_none() {
            return Ok(guidance(s, &p.kind, false));
        }
        self.authorize_write(p.confirm)?;
        let mut body = json!({"type":p.kind,"access":"proxy","jsonData":{}});
        overlay(
            &mut body,
            &[
                ("name", p.name.as_ref().map(|v| json!(v))),
                ("url", p.url.as_ref().map(|v| json!(v))),
                ("access", p.access.as_ref().map(|v| json!(v))),
                ("database", p.database.as_ref().map(|v| json!(v))),
                ("basicAuth", p.basic_auth.map(|v| json!(v))),
                ("withCredentials", p.with_credentials.map(|v| json!(v))),
                ("isDefault", p.is_default.map(|v| json!(v))),
            ],
        )?;
        apply_fields(&mut body, s, &p.fields, false)?;
        if let Some(s) = s {
            for f in s
                .fields
                .iter()
                .filter(|f| f.writable() && f.required && f.depends_on.is_empty())
            {
                let v = if f.target == "root" {
                    &body[&f.key]
                } else if f.section.is_empty() {
                    &body["jsonData"][&f.key]
                } else {
                    &body["jsonData"][&f.section][&f.key]
                };
                if v.is_null() || v.as_str() == Some("") {
                    return Err(invalid("required datasource field missing"));
                }
            }
        }
        let result = client
            .json(Method::POST, &["api", "datasources"], &[], Some(&body))
            .await?;
        let mut result = safe_result(&result, None);
        if let Some(id) = result["uid"]
            .as_str()
            .map(str::to_owned)
            .filter(|id| uid(id).is_ok())
        {
            result["health"] = health(&client, &id).await;
        }
        Ok(result)
    }
    pub async fn update_datasource(&self, p: &UpdateDatasource) -> Result<Value, HandError> {
        uid(&p.uid)?;
        let client = self.client(&p.account_id).await?;
        let current = client
            .json(
                Method::GET,
                &["api", "datasources", "uid", &p.uid],
                &[],
                None,
            )
            .await?;
        let kind = current["type"].as_str().ok_or(HandError::InvalidResponse)?;
        let s = schema(kind)?;
        if !p.schema_reviewed {
            return Ok(guidance(s, kind, true));
        }
        self.authorize_write(p.confirm)?;
        if current["uid"].as_str() != Some(&p.uid)
            || current["readOnly"].as_bool() == Some(true)
            || current["version"].as_u64().is_none()
        {
            return Err(invalid(
                "datasource identity, writable status or version unavailable",
            ));
        }
        let mut body = json!({"jsonData":{}});
        for key in [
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
        ] {
            if let Some(v) = current.get(key) {
                body[key] = v.clone();
            }
        }
        if body["jsonData"].is_null() {
            body["jsonData"] = json!({});
        }
        if !body["jsonData"].is_object() {
            return Err(HandError::InvalidResponse);
        }
        overlay(
            &mut body,
            &[
                ("name", p.name.as_ref().map(|v| json!(v))),
                ("url", p.url.as_ref().map(|v| json!(v))),
                ("access", p.access.as_ref().map(|v| json!(v))),
                ("database", p.database.as_ref().map(|v| json!(v))),
                ("basicAuth", p.basic_auth.map(|v| json!(v))),
                ("isDefault", p.is_default.map(|v| json!(v))),
            ],
        )?;
        apply_fields(&mut body, s, &p.fields, true)?;
        // Changing the destination or auth-related settings of an existing
        // credential-bearing datasource requires the operator's Grafana UI.
        if has_credentials(&current)
            && (body["url"] != current["url"]
                || body["access"] != current["access"]
                || body["jsonData"] != current["jsonData"]
                || body["basicAuth"] != current["basicAuth"])
        {
            return Err(invalid(
                "credential-bearing datasource connection settings must be edited in Grafana UI",
            ));
        }
        let result = client
            .json(
                Method::PUT,
                &["api", "datasources", "uid", &p.uid],
                &[],
                Some(&body),
            )
            .await?;
        let mut result = safe_result(&result, Some(&p.uid));
        result["health"] = health(&client, &p.uid).await;
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schema_bundle_and_secret_boundary() {
        let s = schema("prometheus").unwrap().unwrap();
        assert_eq!(SCHEMAS.get().unwrap().len(), 63);
        let mut body = json!({"jsonData":{}});
        apply_fields(
            &mut body,
            Some(s),
            &BTreeMap::from([("httpMethod".into(), json!("POST"))]),
            false,
        )
        .unwrap();
        assert_eq!(body["jsonData"]["httpMethod"], "POST");
        assert!(
            apply_fields(
                &mut body,
                Some(s),
                &BTreeMap::from([("basicAuthPassword".into(), json!("secret"))]),
                false
            )
            .is_err()
        );
        assert!(validate_url("https://user:pass@example.com").is_err());
        assert!(validate_url("http://prometheus:9090").is_ok());
    }
}
