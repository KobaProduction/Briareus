//! Version-pinned alert API: v0.143 uses v2 rules and v2 history.
//! Only known routes, no arbitrary provider HTTP, no cached write authority.
use super::{SigNozApi, validate_range};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ResolvedAccount, http::ApiSegment,
};
use reqwest::Method;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const RULE_FIELDS: &[&str] = &[
    "alert",
    "alertType",
    "description",
    "ruleType",
    "evalWindow",
    "frequency",
    "condition",
    "labels",
    "annotations",
    "disabled",
    "preferredChannels",
    "version",
    "evaluation",
    "schemaVersion",
    "notificationSettings",
];
const MAX_RULE_BYTES: usize = 256 * 1024;
const MAX_HISTORY_MS: i64 = 31 * 86400 * 1000;

#[derive(Clone, Copy)]
pub(crate) struct RuleSelection<'a> {
    pub id: &'a str,
    pub revision: &'a str,
    pub confirm: bool,
}

pub(crate) struct NotificationRequest<'a> {
    pub rule: RuleSelection<'a>,
    pub channel: &'a str,
    pub request_id: &'a str,
}

pub(crate) struct HistoryWindow<'a> {
    pub id: &'a str,
    pub start: i64,
    pub end: i64,
    pub limit: i64,
    pub cursor: &'a str,
}

impl HistoryWindow<'_> {
    fn validate(&self) -> Result<(), HandError> {
        rule_id(self.id)?;
        validate_range(self.start, self.end, self.limit, 0)?;
        if self.end - self.start > MAX_HISTORY_MS || self.cursor.len() > 4096 {
            return Err(invalid("alert history window or cursor exceeds limit"));
        }
        Ok(())
    }
}

fn invalid(message: &'static str) -> HandError {
    HandError::Invalid(message.into())
}

fn rule_id(id: &str) -> Result<(), HandError> {
    let v = Uuid::parse_str(id).map_err(|_| invalid("invalid alert rule UUID"))?;
    if v.get_version_num() != 7 || v.to_string() != id {
        return Err(invalid("rule ID must be a canonical UUIDv7"));
    }
    Ok(())
}
fn confirmed(confirm: bool) -> Result<(), HandError> {
    if !confirm {
        return Err(invalid(
            "explicit confirmation required for SigNoz mutation",
        ));
    }
    Ok(())
}
// A successful HTTP exchange alone is not a successful SigNoz command.
// The native DELETE contract also permits an empty HTTP 204 response.
fn mutation_ack(status: u16, body: &Value, allow_no_content: bool) -> Result<(), HandError> {
    if status == 204 {
        return if allow_no_content && body.as_object().is_some_and(|v| v.is_empty()) {
            Ok(())
        } else {
            Err(HandError::InvalidResponse)
        };
    }
    if body["status"] != "success" || body.get("error").is_some_and(|v| !v.is_null()) {
        return Err(HandError::InvalidResponse);
    }
    Ok(())
}

fn data(response: &Value) -> Result<&Value, HandError> {
    if response["status"] != "success" {
        return Err(HandError::InvalidResponse);
    }
    response.get("data").ok_or(HandError::InvalidResponse)
}

const SENSITIVE_ALERT_FIELDS: &[&str] = &[
    "password",
    "secret",
    "credential",
    "token",
    "apikey",
    "authorization",
    "webhook",
    "privatekey",
    "cookie",
];

fn public_alert_field(name: &str) -> bool {
    let key: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    !SENSITIVE_ALERT_FIELDS
        .iter()
        .any(|needle| key.contains(needle))
        && !matches!(
            key.as_str(),
            "url"
                | "source"
                | "config"
                | "generatorurl"
                | "relatedlogslink"
                | "relatedtraceslink"
                | "relatedaitraceslink"
        )
}

fn redact(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, _| public_alert_field(name));
            for field in fields.values_mut() {
                redact(field);
            }
        }
        Value::Array(values) => {
            for field in values {
                redact(field);
            }
        }
        _ => {}
    }
}
fn safe(mut response: Value) -> Value {
    redact(&mut response);
    response
}
fn project_channel(channel: &Value) -> Value {
    let mut fields = serde_json::Map::new();
    for key in [
        "id",
        "name",
        "displayName",
        "kind",
        "createdAt",
        "updatedAt",
    ] {
        if let Some(value) = channel.get(key) {
            fields.insert(key.into(), value.clone());
        }
    }
    Value::Object(fields)
}

fn project_rule(rule: &Value) -> Result<Value, HandError> {
    let obj = rule.as_object().ok_or(HandError::InvalidResponse)?;
    let fields = RULE_FIELDS.iter().copied().chain([
        "id",
        "state",
        "createdAt",
        "updatedAt",
        "createAt",
        "updateAt",
    ]);
    let mut out = serde_json::Map::new();
    for key in fields {
        if let Some(v) = obj.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    Ok(safe(Value::Object(out)))
}
fn bounded_rule(v: &Value) -> Result<&serde_json::Map<String, Value>, HandError> {
    let m = v
        .as_object()
        .ok_or_else(|| invalid("alert rule must be a JSON object"))?;
    if v.to_string().len() > MAX_RULE_BYTES
        || m.is_empty()
        || m.keys().any(|k| !RULE_FIELDS.contains(&k.as_str()))
    {
        return Err(invalid(
            "alert rule has unknown fields or exceeds size limit",
        ));
    }
    Ok(m)
}
fn required_create_fields(v: &Value) -> bool {
    v["alert"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256)
        && v["alertType"].is_string()
        && v["ruleType"].is_string()
        && v["condition"]["compositeQuery"]["queries"]
            .as_array()
            .is_some_and(|q| !q.is_empty() && q.len() <= 32)
}

fn validate_create_schema(v: &Value) -> Result<(), HandError> {
    let complete = match v["schemaVersion"].as_str() {
        Some("v2alpha1") => {
            v["condition"]["thresholds"].is_object()
                && v["evaluation"].is_object()
                && v["notificationSettings"].is_object()
        }
        Some("v1") | None => v["evalWindow"].is_string() && v["frequency"].is_string(),
        _ => false,
    };
    if !complete {
        return Err(invalid("unsupported or incomplete alert schema"));
    }
    Ok(())
}

fn threshold_has_channels(threshold: &Value) -> bool {
    threshold["channels"].as_array().is_some_and(|channels| {
        !channels.is_empty()
            && channels
                .iter()
                .all(|channel| channel.as_str().is_some_and(|s| !s.trim().is_empty()))
    })
}

fn validate_direct_routing(v: &Value) -> Result<(), HandError> {
    if v["schemaVersion"] != "v2alpha1"
        || v["notificationSettings"]["usePolicy"] != false
        || v["condition"]["thresholds"]["kind"] != "basic"
    {
        return Ok(());
    }
    let valid = v["condition"]["thresholds"]["spec"]
        .as_array()
        .is_some_and(|spec| !spec.is_empty() && spec.iter().all(threshold_has_channels));
    if !valid {
        return Err(invalid(
            "direct alert routing requires a channel on every basic threshold",
        ));
    }
    Ok(())
}

fn provider_rule_error(error: HandError) -> HandError {
    match error {
        HandError::Unauthorized | HandError::Forbidden => error.provider_rejection(),
        other => other,
    }
}

fn validate_create(v: &Value) -> Result<(), HandError> {
    bounded_rule(v)?;
    if v["disabled"] != true {
        return Err(invalid(
            "create rules disabled; enable explicitly after preview",
        ));
    }
    if !required_create_fields(v) {
        return Err(invalid(
            "complete alert name, type, rule type and query are required",
        ));
    }
    validate_create_schema(v)?;
    validate_direct_routing(v)
}
fn validate_patch(v: &Value) -> Result<(), HandError> {
    let m = bounded_rule(v)?;
    if m.contains_key("disabled")
        || m.contains_key("schemaVersion")
        || m.contains_key("ruleType")
        || m.contains_key("alertType")
    {
        return Err(invalid(
            "use the dedicated enable tool; schema and rule type cannot be changed by patch",
        ));
    }
    Ok(())
}
fn current_revision(rule: &Value, expected: &str) -> Result<(), HandError> {
    if expected.is_empty()
        || expected.len() > 128
        || rule
            .get("updatedAt")
            .or_else(|| rule.get("updateAt"))
            .and_then(Value::as_str)
            != Some(expected)
    {
        return Err(invalid(
            "rule changed or revision unavailable; reload its definition before mutation",
        ));
    }
    Ok(())
}
impl<D: AccountDirectory> SigNozApi<D> {
    async fn alert_client(
        &self,
        account: &str,
    ) -> Result<(ResolvedAccount, std::sync::Arc<JsonHttp>), HandError> {
        let a = self.directory.resolve(account).await?;
        if a.provider != "signoz" || !a.enabled || a.credential.is_empty() {
            return Err(HandError::AccountUnavailable);
        }
        let c = self.http_clients.get_or_create(&a, "SIGNOZ-API-KEY")?;
        Ok((a, c))
    }
    async fn permit(&self, a: &ResolvedAccount, test: bool) -> Result<(), HandError> {
        let owner = self
            .owner_policy
            .as_ref()
            .ok_or_else(|| invalid("SigNoz owner policy unavailable"))?;
        let (allowed, may_test) = owner
            .signoz_grant(&a.id, &a.updated_at)
            .await
            .map_err(|_| invalid("SigNoz owner policy unavailable"))?;
        if !allowed || (test && !may_test) {
            return Err(invalid("SigNoz alert operation disabled by owner policy"));
        }
        Ok(())
    }
    async fn list_rules_v3(c: &JsonHttp, limit: i64, offset: i64) -> Result<Value, HandError> {
        let l = limit.to_string();
        let o = offset.to_string();
        let response = c
            .json(
                Method::GET,
                &["api", "v3", "rules"],
                &[("limit", &l), ("offset", &o)],
                None,
            )
            .await?;
        // The newer endpoint returns summaries, not full rule definitions.
        Ok(safe(response))
    }

    fn page_rules_v2(response: &Value, limit: i64, offset: i64) -> Result<Value, HandError> {
        let rules = data(response)?
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        let items: Vec<_> = rules
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(project_rule)
            .collect::<Result<_, _>>()?;
        Ok(
            json!({"status":"success","data":{"items":items,"total":rules.len(),"offset":offset,"limit":limit}}),
        )
    }

    pub async fn list_alert_rules(
        &self,
        account: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Value, HandError> {
        if !(1..=100).contains(&limit) || !(0..=10000).contains(&offset) {
            return Err(invalid("invalid alert list pagination"));
        }
        let (_, client) = self.alert_client(account).await?;
        // The old endpoint is unpaged; only a 404/405 permits read-only fallback.
        match client
            .json(Method::GET, &["api", "v2", "rules"], &[], None)
            .await
        {
            Err(HandError::UpstreamStatus(404 | 405)) => {
                Self::list_rules_v3(&client, limit, offset).await
            }
            result => Self::page_rules_v2(&result?, limit, offset),
        }
    }
    async fn raw_rule(c: &JsonHttp, id: &str) -> Result<Value, HandError> {
        rule_id(id)?;
        let response = c
            .json(Method::GET, &["api", "v2", "rules", id], &[], None)
            .await?;
        let rule = data(&response)?;
        if rule["id"] != id {
            return Err(HandError::InvalidResponse);
        }
        Ok(rule.clone())
    }
    pub async fn get_alert_rule(&self, account: &str, id: &str) -> Result<Value, HandError> {
        rule_id(id)?;
        let (_, c) = self.alert_client(account).await?;
        Ok(json!({"status":"success","data":project_rule(&Self::raw_rule(&c,id).await?)?}))
    }
    pub async fn triggered_alerts(&self, account: &str) -> Result<Value, HandError> {
        let (_, c) = self.alert_client(account).await?;
        Ok(safe(
            c.json(Method::GET, &["api", "v1", "alerts"], &[], None)
                .await?,
        ))
    }
    async fn fetch_alert_history(
        client: &JsonHttp,
        window: HistoryWindow<'_>,
    ) -> Result<Value, HandError> {
        let start = window.start.to_string();
        let end = window.end.to_string();
        let limit = window.limit.to_string();
        let mut query = vec![
            ("start", start.as_str()),
            ("end", end.as_str()),
            ("limit", limit.as_str()),
            ("order", "desc"),
        ];
        if !window.cursor.is_empty() {
            query.push(("cursor", window.cursor));
        }
        let path = ["api", "v2", "rules", window.id, "history", "timeline"];
        Ok(safe(client.json(Method::GET, &path, &query, None).await?))
    }

    pub async fn alert_history(
        &self,
        account: &str,
        window: HistoryWindow<'_>,
    ) -> Result<Value, HandError> {
        window.validate()?;
        let (_, client) = self.alert_client(account).await?;
        Self::fetch_alert_history(&client, window).await
    }
    pub async fn notification_channels(
        &self,
        account: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Value, HandError> {
        if !(1..=100).contains(&limit) || !(0..=10000).contains(&offset) {
            return Err(invalid("invalid notification channel pagination"));
        }
        let (_, c) = self.alert_client(account).await?;
        Self::channels(&c, limit, offset).await
    }
    async fn channels(c: &JsonHttp, limit: i64, offset: i64) -> Result<Value, HandError> {
        let (l, o) = (limit.to_string(), offset.to_string());
        let response = c
            .json(
                Method::GET,
                &["api", "v2", "notification_channels"],
                &[("limit", &l), ("offset", &o)],
                None,
            )
            .await?;
        let body = data(&response)?;
        let channels = body["channels"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        let total = body["total"].as_u64().ok_or(HandError::InvalidResponse)?;
        // Project only public metadata; upstream channel configuration is sensitive.
        let rows: Vec<_> = channels.iter().map(project_channel).collect();
        Ok(json!({"status":"success","data":{"channels":rows,"total":total}}))
    }
    pub async fn preview_alert(
        &self,
        account: &str,
        rule: &Value,
        start: i64,
        end: i64,
    ) -> Result<Value, HandError> {
        validate_range(start, end, 1, 0)?;
        if end - start > 7 * 86400 * 1000 {
            return Err(invalid("preview time window exceeds seven days"));
        }
        bounded_rule(rule)?;
        let queries = rule["condition"]["compositeQuery"]["queries"]
            .as_array()
            .filter(|q| !q.is_empty() && q.len() <= 32)
            .ok_or_else(|| invalid("rule query is required"))?;
        let payload = json!({"schemaVersion":"v1","start":start,"end":end,"requestType":"time_series","compositeQuery":{"queries":queries},"variables":{}});
        // Only query_range; not rule test endpoint, which sends notifications.
        Ok(safe(self.query_range(account, &payload).await?))
    }
    async fn submit_new_rule(client: &JsonHttp, rule: &Value) -> Result<Value, HandError> {
        let response = client
            .json_response(
                Method::POST,
                &[
                    ApiSegment::Literal("api"),
                    ApiSegment::Literal("v2"),
                    ApiSegment::Literal("rules"),
                ],
                &[],
                Some(rule),
            )
            .await
            .map_err(provider_rule_error)?;
        mutation_ack(response.status, &response.body, false)?;
        Ok(safe(response.body))
    }

    pub async fn create_alert(
        &self,
        account: &str,
        rule: &Value,
        confirm: bool,
    ) -> Result<Value, HandError> {
        confirmed(confirm)?;
        validate_create(rule)?;
        let (account, client) = self.alert_client(account).await?;
        self.permit(&account, false).await?;
        Self::submit_new_rule(&client, rule).await
    }
    pub async fn patch_alert(
        &self,
        account: &str,
        rule: RuleSelection<'_>,
        patch: &Value,
    ) -> Result<Value, HandError> {
        confirmed(rule.confirm)?;
        rule_id(rule.id)?;
        validate_patch(patch)?;
        self.mutate_existing(account, rule, Method::PATCH, Some(patch))
            .await
    }
    pub async fn set_alert_enabled(
        &self,
        account: &str,
        rule: RuleSelection<'_>,
        enabled: bool,
    ) -> Result<Value, HandError> {
        confirmed(rule.confirm)?;
        rule_id(rule.id)?;
        let payload = json!({"disabled":!enabled});
        self.mutate_existing(account, rule, Method::PATCH, Some(&payload))
            .await
    }
    pub async fn delete_alert(
        &self,
        account: &str,
        rule: RuleSelection<'_>,
    ) -> Result<Value, HandError> {
        confirmed(rule.confirm)?;
        rule_id(rule.id)?;
        self.mutate_existing(account, rule, Method::DELETE, None)
            .await
    }
    async fn submit_existing_rule(
        client: &JsonHttp,
        id: &str,
        method: Method,
        payload: Option<&Value>,
    ) -> Result<Value, HandError> {
        let allow_no_content = method == Method::DELETE;
        let response = client
            .json_response(
                method,
                &[
                    ApiSegment::Literal("api"),
                    ApiSegment::Literal("v2"),
                    ApiSegment::Literal("rules"),
                    ApiSegment::Literal(id),
                ],
                &[],
                payload,
            )
            .await
            .map_err(provider_rule_error)?;
        mutation_ack(response.status, &response.body, allow_no_content)?;
        Ok(json!({"accepted":true,"rule_id":id,"provider_response":safe(response.body)}))
    }

    async fn mutate_existing(
        &self,
        account: &str,
        rule: RuleSelection<'_>,
        method: Method,
        payload: Option<&Value>,
    ) -> Result<Value, HandError> {
        let (account, client) = self.alert_client(account).await?;
        self.permit(&account, false).await?;
        current_revision(&Self::raw_rule(&client, rule.id).await?, rule.revision)?;
        // Upstream has no conditional write/CAS; re-evaluate owner policy before dispatch.
        self.permit(&account, false).await?;
        Self::submit_existing_rule(&client, rule.id, method, payload).await
    }
    async fn ensure_test_channel(c: &JsonHttp, channel: &str) -> Result<(), HandError> {
        for offset in (0..1000).step_by(100) {
            let rows = Self::channels(c, 100, offset).await?;
            let data = &rows["data"];
            let found = data["channels"]
                .as_array()
                .ok_or(HandError::InvalidResponse)?
                .iter()
                .any(|entry| entry["displayName"] == channel);
            if found {
                return Ok(());
            }
            let total = data["total"].as_u64();
            if total.is_some_and(|n| n <= offset as u64 + 100) {
                break;
            }
        }
        Err(invalid("notification channel not found in bounded list"))
    }

    fn reserve_test_attempt(&self, account_id: &str, request_id: &str) -> Result<(), HandError> {
        let mut attempts = self
            .test_attempts
            .lock()
            .map_err(|_| HandError::Configuration)?;
        let now = Instant::now();
        attempts.retain(|_, at| now.duration_since(*at) < Duration::from_secs(600));
        let key = (account_id.to_owned(), request_id.to_owned());
        if attempts.contains_key(&key) || attempts.len() >= 256 {
            return Err(invalid(
                "duplicate test request or test deduplication capacity reached",
            ));
        }
        attempts.insert(key, now);
        Ok(())
    }

    async fn dispatch_test_notification(
        client: &JsonHttp,
        rule: &Value,
        channel: &str,
        request_id: &str,
    ) -> Result<Value, HandError> {
        // Reserved request IDs are never replayed after ambiguous upstream failures.
        let response = client
            .json(
                Method::POST,
                &["api", "v2", "rules", "test"],
                &[],
                Some(rule),
            )
            .await?;
        Ok(
            json!({"accepted":true,"request_id":request_id,"channel":channel,"alert_count":data(&response)?.get("alertCount")}),
        )
    }

    pub async fn test_alert_notification(
        &self,
        account: &str,
        request: NotificationRequest<'_>,
    ) -> Result<Value, HandError> {
        confirmed(request.rule.confirm)?;
        rule_id(request.rule.id)?;
        validate_test_delivery_request(request.request_id, request.channel)?;
        let (account, client) = self.alert_client(account).await?;
        self.permit(&account, true).await?;
        let raw = Self::raw_rule(&client, request.rule.id).await?;
        current_revision(&raw, request.rule.revision)?;
        let rule = test_rule(&raw, request.channel, request.request_id)?;
        Self::ensure_test_channel(&client, request.channel).await?;
        self.permit(&account, true).await?;
        self.reserve_test_attempt(&account.id, request.request_id)?;
        Self::dispatch_test_notification(&client, &rule, request.channel, request.request_id).await
    }
}
fn validate_test_delivery_request(request_id: &str, channel: &str) -> Result<(), HandError> {
    let valid_id = Uuid::parse_str(request_id)
        .is_ok_and(|v| v.get_version_num() == 4 && v.to_string() == request_id);
    if !valid_id || channel.is_empty() || channel.len() > 256 {
        return Err(invalid(
            "test needs a channel display name and canonical UUIDv4 request ID",
        ));
    }
    Ok(())
}

fn test_rule_template(raw: &Value) -> Result<Value, HandError> {
    let mut fields = serde_json::Map::new();
    for key in RULE_FIELDS {
        if let Some(value) = raw.get(*key) {
            fields.insert((*key).into(), value.clone());
        }
    }
    let rule = Value::Object(fields);
    if rule["schemaVersion"] != "v2alpha1"
        || rule["condition"]["thresholds"]["kind"] != "basic"
        || !rule["notificationSettings"].is_object()
    {
        return Err(invalid(
            "delivery test requires v2alpha1 basic thresholds; preview is available for other schemas",
        ));
    }
    Ok(rule)
}

fn route_test_thresholds(rule: &mut Value, channel: &str) -> Result<(), HandError> {
    let tiers = rule["condition"]["thresholds"]["spec"]
        .as_array_mut()
        .filter(|tiers| !tiers.is_empty() && tiers.len() <= 16)
        .ok_or_else(|| invalid("invalid direct-routing thresholds"))?;
    for tier in tiers {
        if !tier.is_object() {
            return Err(invalid("invalid threshold"));
        }
        tier["channels"] = json!([channel]);
    }
    Ok(())
}

fn test_rule(raw: &Value, channel: &str, request_id: &str) -> Result<Value, HandError> {
    let mut rule = test_rule_template(raw)?;
    rule["alert"] = json!(format!("Briareus test {request_id}"));
    rule["disabled"] = json!(true);
    rule["notificationSettings"]["usePolicy"] = json!(false);
    rule["notificationSettings"]["renotify"] = json!({"enabled":false});
    rule.as_object_mut().unwrap().remove("preferredChannels");
    route_test_thresholds(&mut rule, channel)?;
    bounded_rule(&rule)?;
    Ok(rule)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mutation_ack_rejects_missing_status_and_provider_error() {
        assert!(mutation_ack(200, &json!({}), true).is_err());
        let provider_error = json!({"status":"error","error":{"message":"private"}});
        assert!(mutation_ack(200, &provider_error, false).is_err());
        let conflicting = json!({"status":"success","error":{"message":"private"}});
        assert!(mutation_ack(200, &conflicting, true).is_err());
    }

    #[test]
    fn mutation_ack_accepts_only_confirmed_success() {
        assert!(mutation_ack(200, &json!({"status":"success","data":{}}), false).is_ok());
        assert!(mutation_ack(201, &json!({"status":"success","data":{}}), false).is_ok());
        assert!(mutation_ack(204, &json!({}), true).is_ok());
        assert!(mutation_ack(204, &json!({}), false).is_err());
    }
    #[test]
    fn rejects_bad_ids_and_unsafe_patches() {
        assert!(rule_id("018f0000-0000-7000-8000-000000000001").is_ok());
        for v in ["../rules", "abc", "018f0000-0000-4000-8000-000000000001"] {
            assert!(rule_id(v).is_err());
        }
        assert!(validate_patch(&json!({"disabled":true})).is_err());
        assert!(validate_patch(&json!({"url":"https://evil.invalid"})).is_err());
        assert!(validate_patch(&json!({"description":"new"})).is_ok());
        assert!(current_revision(&json!({"updateAt":"a"}), "b").is_err());
        assert!(current_revision(&json!({"updatedAt":"a"}), "a").is_ok());
    }
    #[test]
    fn test_delivery_has_one_receiver_and_never_uses_saved_rule_name() {
        let raw = json!({"alert":"existing","schemaVersion":"v2alpha1","condition":{"thresholds":{"kind":"basic","spec":[{"channels":["old"]},{"channels":["other"]}]}},"notificationSettings":{"usePolicy":true,"renotify":{"enabled":true}},"preferredChannels":["old"]});
        let v = test_rule(&raw, "fixture", "id").unwrap();
        assert_ne!(v["alert"], raw["alert"]);
        assert_eq!(v["notificationSettings"]["usePolicy"], false);
        assert!(v.get("preferredChannels").is_none());
        for tier in v["condition"]["thresholds"]["spec"].as_array().unwrap() {
            assert_eq!(tier["channels"], json!(["fixture"]));
        }
        assert_eq!(raw["notificationSettings"]["usePolicy"], true);
        assert!(test_rule(&json!({"schemaVersion":"v1"}), "x", "id").is_err());
    }
    fn valid_create_rule() -> Value {
        serde_json::from_str(r#"{"disabled":true,"alert":"Disk full","alertType":"METRIC_BASED","ruleType":"threshold","condition":{"compositeQuery":{"queries":[{"name":"A"}]},"thresholds":{"kind":"basic","spec":[{"channels":["ops"]}]}},"schemaVersion":"v2alpha1","evaluation":{},"notificationSettings":{"usePolicy":false}}"#).unwrap()
    }

    #[test]
    fn create_rule_requires_disabled_complete_and_supported_schema() {
        let mut rule = valid_create_rule();
        assert!(validate_create(&rule).is_ok());
        rule["disabled"] = json!(false);
        assert!(validate_create(&rule).is_err());
        rule["disabled"] = json!(true);
        rule["condition"]["compositeQuery"]["queries"] = json!([]);
        assert!(validate_create(&rule).is_err());
        rule["condition"]["compositeQuery"]["queries"] = json!([{"name":"A"}]);
        rule["schemaVersion"] = json!("unsupported");
        assert!(validate_create(&rule).is_err());
        rule["schemaVersion"] = json!("v1");
        assert!(validate_create(&rule).is_err());
        rule["evalWindow"] = json!("5m");
        rule["frequency"] = json!("1m");
        assert!(validate_create(&rule).is_ok());
    }

    #[test]
    fn create_direct_route_rejects_empty_channels_on_every_threshold() {
        let mut rule = valid_create_rule();
        assert!(validate_create(&rule).is_ok());
        rule["condition"]["thresholds"]["spec"] = json!([{"channels":["ops"]},{"channels":[]}]);
        assert!(validate_create(&rule).is_err());
        rule["condition"]["thresholds"]["spec"] = json!([{"channels":["ops"]},{"channels":[" "]}]);
        assert!(validate_create(&rule).is_err());
        rule["condition"]["thresholds"]["spec"] =
            json!([{"channels":["ops"]},{"channels":["pager"]}]);
        assert!(validate_create(&rule).is_ok());
        rule["notificationSettings"]["usePolicy"] = json!(true);
        rule["condition"]["thresholds"]["spec"] = json!([]);
        assert!(validate_create(&rule).is_ok());
    }

    #[test]
    fn test_delivery_request_rejects_noncanonical_id_and_missing_channel() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        assert!(validate_test_delivery_request(id, "operations").is_ok());
        assert!(validate_test_delivery_request(id, "").is_err());
        assert!(validate_test_delivery_request(id, &"x".repeat(257)).is_err());
        assert!(validate_test_delivery_request("not-a-uuid", "operations").is_err());
        assert!(validate_test_delivery_request(&id.to_uppercase(), "operations").is_err());
        assert!(
            validate_test_delivery_request("018f0000-0000-7000-8000-000000000001", "operations")
                .is_err()
        );
    }

    #[test]
    fn channel_projection_excludes_provider_configuration() {
        let channel = json!({"id":"a","displayName":"ops","kind":"webhook","config":{"token":"secret"},"url":"https://private"});
        let projected = project_channel(&channel);
        assert_eq!(projected["displayName"], "ops");
        assert_eq!(projected["kind"], "webhook");
        assert!(projected.get("config").is_none());
        assert!(projected.get("url").is_none());
    }

    #[test]
    fn nested_redaction_filters_secrets_without_erasing_safe_queries() {
        let result = safe(
            json!({"data":[{"api_key":"secret","details":{"Authorization":"hidden","query":"rate"},"relatedLogsLink":"private"}]}),
        );
        assert_eq!(result["data"][0]["details"]["query"], "rate");
        assert!(result["data"][0].get("api_key").is_none());
        assert!(result["data"][0]["details"].get("Authorization").is_none());
        assert!(result["data"][0].get("relatedLogsLink").is_none());
    }

    #[test]
    fn response_removes_secret_fields() {
        let r=project_rule(&json!({"id":"x","condition":{"query":"safe","token":"secret"},"source":"https://secret","unknown":"secret"})).unwrap();
        assert_eq!(r["condition"]["query"], "safe");
        assert!(!r.to_string().contains("secret"));
    }
}
