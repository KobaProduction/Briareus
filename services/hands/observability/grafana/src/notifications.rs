//! Grafana 13 native notification-template and selected receiver-test contracts.
//! No generic provider URL, credential payload, alert rule, or routing mutation.
use crate::grafana::{GrafanaApi, invalid};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp, http::ApiSegment};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{Mutex, OnceLock},
};
use uuid::Uuid;

const API: &[&str] = &[
    "apis",
    "notifications.alerting.grafana.app",
    "v1beta1",
    "namespaces",
];
const TEMPLATE_TEST: &[&str] = &[
    "api",
    "alertmanager",
    "grafana",
    "config",
    "api",
    "v1",
    "templates",
    "test",
];
const MAX_TEMPLATE: usize = 16 * 1024;
const MAX_ALERTS: usize = 16;
const MAX_GROUPS: usize = 100;
static ATTEMPTED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn default_namespace() -> String {
    "default".into()
}
fn grafana_kind() -> String {
    "grafana".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct TemplateRead {
    pub account_id: String,
    #[serde(default = "default_namespace")]
    pub namespace: String,
    pub operation: String,
    pub name: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct TemplateWrite {
    pub account_id: String,
    #[serde(default = "default_namespace")]
    pub namespace: String,
    pub operation: String,
    pub name: String,
    pub content: Option<String>,
    #[serde(default = "grafana_kind")]
    pub kind: String,
    pub expected_resource_version: Option<String>,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct SyntheticAlert {
    pub status: String,
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct TemplatePreview {
    pub account_id: String,
    pub name: String,
    pub template: String,
    #[serde(default = "grafana_kind")]
    pub kind: String,
    pub alerts: Vec<SyntheticAlert>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct ReceiverTest {
    pub account_id: String,
    #[serde(default = "default_namespace")]
    pub namespace: String,
    pub receiver_uid: String,
    pub integration_uid: String,
    pub request_id: String,
    pub alert: SyntheticAlert,
    #[serde(default)]
    pub confirm: bool,
}

fn selector(value: &str) -> Result<(), HandError> {
    if value.is_empty()
        || value.len() > 128
        || value == "."
        || value == ".."
        || !value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'_')
        })
    {
        return Err(invalid("invalid Grafana notification identifier"));
    }
    Ok(())
}

fn namespace(value: &str) -> Result<(), HandError> {
    selector(value)?;
    if value != "default" && !value.starts_with("org-") && !value.starts_with("stacks-") {
        return Err(invalid(
            "namespace must be default, org-<id> or stacks-<id>",
        ));
    }
    Ok(())
}

fn path<'a>(ns: &'a str, resource: &'a str, name: Option<&'a str>) -> Vec<ApiSegment<'a>> {
    let mut path = API
        .iter()
        .copied()
        .map(ApiSegment::Literal)
        .collect::<Vec<_>>();
    path.extend([ApiSegment::Opaque(ns), ApiSegment::Literal(resource)]);
    if let Some(name) = name {
        path.push(ApiSegment::Opaque(name));
    }
    path
}

fn bounded_strings(map: &BTreeMap<String, String>) -> Result<(), HandError> {
    if map.len() > 32
        || map.iter().any(|(key, value)| {
            key.is_empty()
                || key.len() > 128
                || value.len() > 2048
                || key.chars().any(char::is_control)
        })
    {
        return Err(invalid("alert labels or annotations exceed bounds"));
    }
    Ok(())
}

fn validate_alert(alert: &SyntheticAlert) -> Result<(), HandError> {
    if !matches!(alert.status.as_str(), "firing" | "resolved") {
        return Err(invalid("synthetic alert status must be firing or resolved"));
    }
    bounded_strings(&alert.labels)?;
    bounded_strings(&alert.annotations)
}

fn postable_alert(alert: &SyntheticAlert) -> Value {
    use chrono::{Duration, Utc};
    let now = Utc::now();
    let ends = if alert.status == "resolved" {
        now - Duration::seconds(1)
    } else {
        now + Duration::hours(1)
    };
    json!({
        "labels":alert.labels, "annotations":alert.annotations,
        "startsAt":(now-Duration::minutes(5)).to_rfc3339(), "endsAt":ends.to_rfc3339()
    })
}

fn require_confirm(confirm: bool) -> Result<(), HandError> {
    if !confirm {
        return Err(invalid("explicit confirmation required"));
    }
    Ok(())
}

fn validate_template_content(content: &str, kind: &str) -> Result<(), HandError> {
    if content.trim().is_empty() || content.len() > MAX_TEMPLATE || kind != "grafana" {
        return Err(invalid(
            "expected bounded Grafana notification template content",
        ));
    }
    Ok(())
}

fn template_projection(item: &Value) -> Result<Value, HandError> {
    let name = item["metadata"]["name"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    let version = item["metadata"]["resourceVersion"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    let content = item["spec"]["content"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    if name.len() > 128 || version.len() > 128 || content.len() > MAX_TEMPLATE {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"name":name,"resource_version":version,
        "title":item["spec"]["title"],"kind":item["spec"]["kind"],"content":content}))
}

fn template_list_projection(value: &Value) -> Result<Value, HandError> {
    let items = value["items"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    if items.len() > MAX_GROUPS {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"groups":items.iter().map(template_projection).collect::<Result<Vec<_>, _>>()?}))
}

fn template_create_body(input: &TemplateWrite) -> Result<Value, HandError> {
    let content = input
        .content
        .as_deref()
        .ok_or_else(|| invalid("template content required"))?;
    validate_template_content(content, &input.kind)?;
    if input.expected_resource_version.is_some() {
        return Err(invalid("create must not include resourceVersion"));
    }
    Ok(template_object(input))
}

fn template_object(input: &TemplateWrite) -> Value {
    let mut metadata = json!({"name":input.name});
    if let Some(version) = &input.expected_resource_version {
        metadata["resourceVersion"] = json!(version);
    }
    json!({"apiVersion":"notifications.alerting.grafana.app/v1beta1",
        "kind":"TemplateGroup", "metadata":metadata,
        "spec":{"title":input.name,"kind":input.kind,"content":input.content}})
}

fn validate_version(version: &str) -> Result<(), HandError> {
    if version.is_empty()
        || version.len() > 128
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(invalid("invalid or missing resourceVersion"));
    }
    Ok(())
}

fn preview_items<'a>(value: &'a Value, key: &str) -> Result<&'a [Value], HandError> {
    match value.get(key) {
        Some(Value::Array(items)) if items.len() <= 32 => Ok(items),
        None | Some(Value::Null) => Ok(&[]),
        _ => Err(HandError::InvalidResponse),
    }
}

fn preview_rendered_item(item: &Value) -> Result<Value, HandError> {
    let text = item["text"].as_str().ok_or(HandError::InvalidResponse)?;
    if text.len() > MAX_TEMPLATE {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"name":item["name"],"scope":item["scope"],"text":text}))
}

fn preview_error_item(item: &Value) -> Result<Value, HandError> {
    let kind = item["kind"].as_str().ok_or(HandError::InvalidResponse)?;
    if !matches!(kind, "invalid_template" | "execution_error") {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({
        "kind":kind, "name":item["name"],
        "message":"Grafana template validation failed",
    }))
}

fn preview_projection(result: &Value) -> Result<Value, HandError> {
    if result.get("results").is_none() && result.get("errors").is_none() {
        return Err(HandError::InvalidResponse);
    }
    let rendered = preview_items(result, "results")?
        .iter()
        .map(preview_rendered_item)
        .collect::<Result<Vec<_>, _>>()?;
    let errors = preview_items(result, "errors")?
        .iter()
        .map(preview_error_item)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"rendered":rendered,"errors":errors,"sent":false,"saved":false}))
}

fn receiver_integration<'a>(
    receiver: &'a Value,
    input: &ReceiverTest,
) -> Result<&'a Value, HandError> {
    if receiver["metadata"]["name"] != input.receiver_uid
        || receiver["metadata"]["namespace"] != input.namespace
    {
        return Err(HandError::InvalidResponse);
    }
    receiver["spec"]["integrations"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .find(|integration| integration["uid"] == input.integration_uid)
        .ok_or_else(|| invalid("selected receiver integration no longer exists"))
}

fn receiver_test_payload(input: &ReceiverTest, receiver: &Value) -> Result<Value, HandError> {
    let integration = receiver_integration(receiver, input)?;
    let kind = integration["type"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    let version = integration["version"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    if kind.len() > 64 || version.len() > 16 {
        return Err(HandError::InvalidResponse);
    }
    let mut alert = postable_alert(&input.alert);
    alert["labels"]["briareus_test"] = json!("true");
    alert["annotations"]["briareus_test_request"] = json!(input.request_id);
    Ok(
        json!({"integration":{"uid":input.integration_uid,"type":kind,"version":version},"alert":alert}),
    )
}

fn admit_one_test(id: &str) -> Result<(), HandError> {
    if Uuid::parse_str(id).is_err() {
        return Err(invalid("request_id must be a UUID"));
    }
    let seen = ATTEMPTED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut seen = seen.lock().map_err(|_| HandError::Transport)?;
    if seen.contains(id) {
        return Err(invalid("test request already attempted; never replay"));
    }
    if seen.len() >= 4096 {
        return Err(invalid("test request admission capacity exhausted"));
    }
    seen.insert(id.to_owned());
    Ok(())
}

fn receiver_test_projection(response: &Value, input: &ReceiverTest) -> Result<Value, HandError> {
    if response["status"] != "success" {
        return Err(HandError::InvalidResponse);
    }
    Ok(
        json!({"request_id":input.request_id,"receiver_uid":input.receiver_uid,
        "integration_uid":input.integration_uid,"status":"provider_accepted",
        "delivery_confirmed":false,"automatic_retry":false}),
    )
}

fn public_integration(item: &Value) -> Result<Value, HandError> {
    let uid = item["uid"].as_str().ok_or(HandError::InvalidResponse)?;
    let kind = item["type"].as_str().ok_or(HandError::InvalidResponse)?;
    selector(uid)?;
    if kind.len() > 64 {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"uid":uid,"type":kind,"version":item["version"]}))
}

fn public_receiver_list(items: &[Value]) -> Result<Value, HandError> {
    if items.len() > MAX_GROUPS {
        return Err(HandError::InvalidResponse);
    }
    let receivers = items
        .iter()
        .map(public_receiver)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"receivers":receivers}))
}

fn public_receiver(value: &Value) -> Result<Value, HandError> {
    let name = value["metadata"]["name"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    selector(name)?;
    let title = value["spec"]["title"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    if title.len() > 256 {
        return Err(HandError::InvalidResponse);
    }
    let items = value["spec"]["integrations"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let integrations = items
        .iter()
        .map(public_integration)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"uid":name,"title":title,"integrations":integrations}))
}

impl<D: AccountDirectory> GrafanaApi<D> {
    async fn receiver_document(
        client: &JsonHttp,
        namespace_id: &str,
        receiver_uid: Option<&str>,
    ) -> Result<Value, HandError> {
        Ok(client
            .json_response(
                Method::GET,
                &path(namespace_id, "receivers", receiver_uid),
                &[],
                None,
            )
            .await?
            .body)
    }

    pub async fn read_receivers(
        &self,
        account_id: &str,
        namespace_id: &str,
        receiver_uid: Option<&str>,
    ) -> Result<Value, HandError> {
        namespace(namespace_id)?;
        if let Some(uid) = receiver_uid {
            selector(uid)?;
        }
        let client = self.client(account_id).await?;
        let value = Self::receiver_document(&client, namespace_id, receiver_uid).await?;
        if let Some(uid) = receiver_uid {
            if value["metadata"]["name"] != uid {
                return Err(HandError::InvalidResponse);
            }
            return public_receiver(&value);
        }
        public_receiver_list(
            value["items"]
                .as_array()
                .ok_or(HandError::InvalidResponse)?,
        )
    }

    async fn read_template_list(client: &JsonHttp, namespace_id: &str) -> Result<Value, HandError> {
        let response = client
            .json_response(
                Method::GET,
                &path(namespace_id, "templategroups", None),
                &[],
                None,
            )
            .await?
            .body;
        template_list_projection(&response)
    }

    async fn read_template(
        client: &JsonHttp,
        namespace_id: &str,
        name: &str,
    ) -> Result<Value, HandError> {
        selector(name)?;
        let response = client
            .json_response(
                Method::GET,
                &path(namespace_id, "templategroups", Some(name)),
                &[],
                None,
            )
            .await?
            .body;
        template_projection(&response)
    }

    pub async fn notification_templates(&self, input: &TemplateRead) -> Result<Value, HandError> {
        namespace(&input.namespace)?;
        let client = self.client(&input.account_id).await?;
        match input.operation.as_str() {
            "list" if input.name.is_none() => {
                Self::read_template_list(&client, &input.namespace).await
            }
            "get" => {
                let name = input
                    .name
                    .as_deref()
                    .ok_or_else(|| invalid("template name required"))?;
                Self::read_template(&client, &input.namespace, name).await
            }
            _ => Err(invalid("operation must be list or get")),
        }
    }

    async fn create_notification_template(
        &self,
        input: &TemplateWrite,
        client: &JsonHttp,
    ) -> Result<Value, HandError> {
        let body = template_create_body(input)?;
        let response = client
            .json_response(
                Method::POST,
                &path(&input.namespace, "templategroups", None),
                &[],
                Some(&body),
            )
            .await?
            .body;
        template_projection(&response)
    }

    pub async fn notification_templates_write(
        &self,
        input: &TemplateWrite,
    ) -> Result<Value, HandError> {
        require_confirm(input.confirm)?;
        namespace(&input.namespace)?;
        selector(&input.name)?;
        let client = self.client(&input.account_id).await?;
        match input.operation.as_str() {
            "create" => self.create_notification_template(input, &client).await,
            "update" | "delete" => self.update_or_delete_template(input, &client).await,
            _ => Err(invalid("operation must be create, update or delete")),
        }
    }

    async fn template_preflight<'a>(
        input: &'a TemplateWrite,
        client: &JsonHttp,
    ) -> Result<Vec<ApiSegment<'a>>, HandError> {
        let expected = input
            .expected_resource_version
            .as_deref()
            .ok_or_else(|| invalid("expected_resource_version required"))?;
        validate_version(expected)?;
        let item_path = path(&input.namespace, "templategroups", Some(&input.name));
        let current = client
            .json_response(Method::GET, &item_path, &[], None)
            .await?
            .body;
        if current["metadata"]["name"] != input.name
            || current["metadata"]["resourceVersion"] != expected
        {
            return Err(invalid("template changed since selection; reload"));
        }
        Ok(item_path)
    }

    async fn delete_notification_template(
        client: &JsonHttp,
        item_path: &[ApiSegment<'_>],
        name: &str,
    ) -> Result<Value, HandError> {
        client
            .json_response(Method::DELETE, item_path, &[], None)
            .await?;
        Ok(json!({
            "name":name, "status":"deleted", "preflight_compared":true,
        }))
    }

    async fn update_notification_template(
        client: &JsonHttp,
        input: &TemplateWrite,
        item_path: &[ApiSegment<'_>],
    ) -> Result<Value, HandError> {
        let content = input
            .content
            .as_deref()
            .ok_or_else(|| invalid("template content required"))?;
        validate_template_content(content, &input.kind)?;
        let body = template_object(input);
        let response = client
            .json_response(Method::PUT, item_path, &[], Some(&body))
            .await?
            .body;
        template_projection(&response)
    }

    async fn update_or_delete_template(
        &self,
        input: &TemplateWrite,
        client: &JsonHttp,
    ) -> Result<Value, HandError> {
        let item_path = Self::template_preflight(input, client).await?;
        if input.operation == "delete" {
            return Self::delete_notification_template(client, &item_path, &input.name).await;
        }
        Self::update_notification_template(client, input, &item_path).await
    }

    pub async fn preview_notification_template(
        &self,
        input: &TemplatePreview,
    ) -> Result<Value, HandError> {
        selector(&input.name)?;
        validate_template_content(&input.template, &input.kind)?;
        if input.alerts.is_empty() || input.alerts.len() > MAX_ALERTS {
            return Err(invalid("template preview requires 1..16 synthetic alerts"));
        }
        for alert in &input.alerts {
            validate_alert(alert)?;
        }
        let client = self.client(&input.account_id).await?;
        let payload = json!({"name":input.name,"kind":input.kind,"template":input.template,
            "alerts":input.alerts.iter().map(postable_alert).collect::<Vec<_>>()});
        let value = client
            .json(Method::POST, TEMPLATE_TEST, &[], Some(&payload))
            .await?;
        preview_projection(&value)
    }

    async fn receiver_for_test<'a>(
        input: &'a ReceiverTest,
        client: &JsonHttp,
    ) -> Result<(Vec<ApiSegment<'a>>, Value), HandError> {
        let receiver_path = path(&input.namespace, "receivers", Some(&input.receiver_uid));
        let receiver = client
            .json_response(Method::GET, &receiver_path, &[], None)
            .await?
            .body;
        Ok((receiver_path, receiver))
    }

    async fn dispatch_receiver_test(
        client: &JsonHttp,
        receiver_path: &[ApiSegment<'_>],
        payload: &Value,
    ) -> Result<Value, HandError> {
        let mut endpoint = receiver_path.to_vec();
        endpoint.push(ApiSegment::Literal("test"));
        Ok(client
            .json_response(Method::POST, &endpoint, &[], Some(payload))
            .await?
            .body)
    }

    pub async fn test_contact_point(&self, input: &ReceiverTest) -> Result<Value, HandError> {
        require_confirm(input.confirm)?;
        namespace(&input.namespace)?;
        selector(&input.receiver_uid)?;
        selector(&input.integration_uid)?;
        validate_alert(&input.alert)?;
        let client = self.client(&input.account_id).await?;
        let (receiver_path, receiver) = Self::receiver_for_test(input, &client).await?;
        let payload = receiver_test_payload(input, &receiver)?;
        // Consume before network dispatch; ambiguous outcomes must never be replayed automatically.
        admit_one_test(&input.request_id)?;
        let response = Self::dispatch_receiver_test(&client, &receiver_path, &payload).await?;
        receiver_test_projection(&response, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receiver() -> Value {
        json!({"metadata":{"name":"ops","namespace":"default"},"spec":{"title":"Ops",
            "integrations":[{"uid":"telegram1","type":"telegram","version":"1",
                "settings":{"bottoken":"never-return-this"}}]}})
    }
    fn input() -> ReceiverTest {
        ReceiverTest {
            account_id: "fixture".into(),
            namespace: "default".into(),
            receiver_uid: "ops".into(),
            integration_uid: "telegram1".into(),
            request_id: Uuid::new_v4().to_string(),
            alert: SyntheticAlert {
                status: "firing".into(),
                labels: BTreeMap::new(),
                annotations: BTreeMap::new(),
            },
            confirm: true,
        }
    }
    #[test]
    fn receiver_test_uses_only_saved_integration_uid_and_no_secrets() {
        let body = receiver_test_payload(&input(), &receiver()).unwrap();
        assert_eq!(body["integration"]["uid"], "telegram1");
        assert_eq!(body["alert"]["labels"]["briareus_test"], "true");
        assert!(!body.to_string().contains("never-return-this"));
        let mut wrong = input();
        wrong.integration_uid = "unknown".into();
        assert!(receiver_test_payload(&wrong, &receiver()).is_err());
    }
    #[test]
    fn template_guard_rejects_bad_names_and_oversized_content() {
        assert!(selector("../etc").is_err());
        assert!(namespace("untrusted").is_err());
        assert!(validate_template_content(&"x".repeat(MAX_TEMPLATE + 1), "grafana").is_err());
        assert!(validate_template_content("{{ define \"ru\" }}ok{{ end }}", "grafana").is_ok());
    }
    #[test]
    fn test_request_ids_are_single_use() {
        let id = Uuid::new_v4().to_string();
        assert!(admit_one_test(&id).is_ok());
        assert!(admit_one_test(&id).is_err());
    }
}
