//! Version-pinned alert API: v0.143 uses v2 rules and v2 history.
//! Only known routes, no arbitrary provider HTTP, no cached write authority.
use super::{SigNozApi, validate_range};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ResolvedAccount, http::ApiSegment,
};
use reqwest::Method;
use serde::Deserialize;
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

// Keys in provider payloads are dynamic, but credentials and destination
// URLs/configuration must not be forwarded to the MCP client. Free-text rule
// expressions are retained; callers must not put secrets into expressions.
fn redact(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.retain(|k, _| {
                let key: String = k
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .flat_map(char::to_lowercase)
                    .collect();
                ![
                    "password",
                    "secret",
                    "credential",
                    "token",
                    "apikey",
                    "authorization",
                    "webhook",
                    "privatekey",
                    "cookie",
                ]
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
            });
            for x in m.values_mut() {
                redact(x)
            }
        }
        Value::Array(a) => {
            for x in a {
                redact(x)
            }
        }
        _ => {}
    }
}
fn safe(mut response: Value) -> Value {
    redact(&mut response);
    response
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
fn validate_create(v: &Value) -> Result<(), HandError> {
    bounded_rule(v)?;
    if v["disabled"] != true {
        return Err(invalid(
            "create rules disabled; enable explicitly after preview",
        ));
    }
    if !v["alert"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256)
        || !v["alertType"].is_string()
        || !v["ruleType"].is_string()
        || !v["condition"]["compositeQuery"]["queries"]
            .as_array()
            .is_some_and(|q| !q.is_empty() && q.len() <= 32)
    {
        return Err(invalid(
            "complete alert name, type, rule type and query are required",
        ));
    }
    match v["schemaVersion"].as_str() {
        Some("v2alpha1")
            if v["condition"]["thresholds"].is_object()
                && v["evaluation"].is_object()
                && v["notificationSettings"].is_object() => {}
        Some("v1") | None if v["evalWindow"].is_string() && v["frequency"].is_string() => {}
        _ => return Err(invalid("unsupported or incomplete alert schema")),
    }
    if v["schemaVersion"] == "v2alpha1"
        && v["notificationSettings"]["usePolicy"] == false
        && v["condition"]["thresholds"]["kind"] == "basic"
    {
        let valid = v["condition"]["thresholds"]["spec"]
            .as_array()
            .is_some_and(|spec| {
                !spec.is_empty()
                    && spec.iter().all(|threshold| {
                        threshold["channels"].as_array().is_some_and(|channels| {
                            !channels.is_empty()
                                && channels.iter().all(|channel| {
                                    channel.as_str().is_some_and(|name| !name.trim().is_empty())
                                })
                        })
                    })
            });
        if !valid {
            return Err(invalid(
                "direct alert routing requires a channel on every basic threshold",
            ));
        }
    }
    Ok(())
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
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    account_id: String,
    account_revision: String,
    writes_enabled: bool,
    test_notifications_enabled: bool,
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
        let p = self
            .policy
            .as_ref()
            .ok_or_else(|| invalid("SigNoz writes disabled: policy unavailable"))?;
        let body = p
            .json(
                Method::GET,
                &["internal", "runtime-settings", "signoz"],
                &[("account_id", &a.id), ("account_revision", &a.updated_at)],
                None,
            )
            .await?;
        let grant: Grant = serde_json::from_value(body).map_err(|_| HandError::InvalidResponse)?;
        if grant.account_id != a.id
            || grant.account_revision != a.updated_at
            || !grant.writes_enabled
            || (test && !grant.test_notifications_enabled)
        {
            return Err(invalid(
                "SigNoz alert operation disabled by Control Panel policy",
            ));
        }
        Ok(())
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
        let (_, c) = self.alert_client(account).await?;
        // v0.143 list is unpaged; bounded transport and local pagination.
        // On newer servers the old GET is removed (405/404); retry only a read.
        let result = c
            .json(Method::GET, &["api", "v2", "rules"], &[], None)
            .await;
        let result = match result {
            Err(HandError::UpstreamStatus(404 | 405)) => {
                let l = limit.to_string();
                let o = offset.to_string();
                let v = c
                    .json(
                        Method::GET,
                        &["api", "v3", "rules"],
                        &[("limit", &l), ("offset", &o)],
                        None,
                    )
                    .await?;
                // v3 returns summaries, not full rule definitions.
                return Ok(safe(v));
            }
            x => x?,
        };
        let rules = data(&result)?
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
    pub async fn alert_history(
        &self,
        account: &str,
        id: &str,
        start: i64,
        end: i64,
        limit: i64,
        cursor: &str,
    ) -> Result<Value, HandError> {
        rule_id(id)?;
        validate_range(start, end, limit, 0)?;
        if end - start > MAX_HISTORY_MS || cursor.len() > 4096 {
            return Err(invalid("alert history window or cursor exceeds limit"));
        }
        let (_, c) = self.alert_client(account).await?;
        let (s, e, l) = (start.to_string(), end.to_string(), limit.to_string());
        let mut q = vec![
            ("start", s.as_str()),
            ("end", e.as_str()),
            ("limit", l.as_str()),
            ("order", "desc"),
        ];
        if !cursor.is_empty() {
            q.push(("cursor", cursor));
        }
        Ok(safe(
            c.json(
                Method::GET,
                &["api", "v2", "rules", id, "history", "timeline"],
                &q,
                None,
            )
            .await?,
        ))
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
        let v = c
            .json(
                Method::GET,
                &["api", "v2", "notification_channels"],
                &[("limit", &l), ("offset", &o)],
                None,
            )
            .await?;
        let d = data(&v)?;
        let channels = d["channels"].as_array().ok_or(HandError::InvalidResponse)?;
        let total = d["total"].as_u64().ok_or(HandError::InvalidResponse)?;
        // Never return the config object, even if a future API includes it.
        let rows: Vec<_> = channels
            .iter()
            .map(|x| {
                let mut m = serde_json::Map::new();
                for k in [
                    "id",
                    "name",
                    "displayName",
                    "kind",
                    "createdAt",
                    "updatedAt",
                ] {
                    if let Some(v) = x.get(k) {
                        m.insert(k.into(), v.clone());
                    }
                }
                Value::Object(m)
            })
            .collect();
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
    pub async fn create_alert(
        &self,
        account: &str,
        rule: &Value,
        confirm: bool,
    ) -> Result<Value, HandError> {
        confirmed(confirm)?;
        validate_create(rule)?;
        let (a, c) = self.alert_client(account).await?;
        self.permit(&a, false).await?;
        let response = c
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
            .map_err(|error| match error {
                HandError::Unauthorized | HandError::Forbidden => error.provider_rejection(),
                other => other,
            })?;
        mutation_ack(response.status, &response.body, false)?;
        Ok(safe(response.body))
    }
    pub async fn patch_alert(
        &self,
        account: &str,
        id: &str,
        revision: &str,
        patch: &Value,
        confirm: bool,
    ) -> Result<Value, HandError> {
        confirmed(confirm)?;
        rule_id(id)?;
        validate_patch(patch)?;
        self.mutate_existing(account, id, revision, Method::PATCH, Some(patch))
            .await
    }
    pub async fn set_alert_enabled(
        &self,
        account: &str,
        id: &str,
        revision: &str,
        enabled: bool,
        confirm: bool,
    ) -> Result<Value, HandError> {
        confirmed(confirm)?;
        rule_id(id)?;
        self.mutate_existing(
            account,
            id,
            revision,
            Method::PATCH,
            Some(&json!({"disabled":!enabled})),
        )
        .await
    }
    pub async fn delete_alert(
        &self,
        account: &str,
        id: &str,
        revision: &str,
        confirm: bool,
    ) -> Result<Value, HandError> {
        confirmed(confirm)?;
        rule_id(id)?;
        self.mutate_existing(account, id, revision, Method::DELETE, None)
            .await
    }
    async fn mutate_existing(
        &self,
        account: &str,
        id: &str,
        revision: &str,
        method: Method,
        payload: Option<&Value>,
    ) -> Result<Value, HandError> {
        let (a, c) = self.alert_client(account).await?;
        self.permit(&a, false).await?;
        current_revision(&Self::raw_rule(&c, id).await?, revision)?;
        // Read policy again immediately before dispatch. Upstream has no
        // conditional write/CAS; do not claim an atomic cross-provider lock.
        self.permit(&a, false).await?;
        let allow_no_content = method == Method::DELETE;
        let response = c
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
            .map_err(|error| match error {
                HandError::Unauthorized | HandError::Forbidden => error.provider_rejection(),
                other => other,
            })?;
        mutation_ack(response.status, &response.body, allow_no_content)?;
        Ok(json!({"accepted":true,"rule_id":id,"provider_response":safe(response.body)}))
    }
    // A real delivery test is not a validation call. Restrict it to one
    // listed channel, direct routing, a unique test name and a one-use request ID.
    pub async fn test_alert_notification(
        &self,
        account: &str,
        id: &str,
        revision: &str,
        channel: &str,
        request_id: &str,
        confirm: bool,
    ) -> Result<Value, HandError> {
        confirmed(confirm)?;
        rule_id(id)?;
        if !Uuid::parse_str(request_id)
            .is_ok_and(|v| v.get_version_num() == 4 && v.to_string() == request_id)
            || channel.is_empty()
            || channel.len() > 256
        {
            return Err(invalid(
                "test needs a channel display name and canonical UUIDv4 request ID",
            ));
        }
        let (a, c) = self.alert_client(account).await?;
        self.permit(&a, true).await?;
        let raw = Self::raw_rule(&c, id).await?;
        current_revision(&raw, revision)?;
        let rule = test_rule(&raw, channel, request_id)?;
        // Confirm exact channel exists, no implicit default or policy routing.
        let mut found = false;
        for offset in (0..1000).step_by(100) {
            let rows = Self::channels(&c, 100, offset).await?;
            let d = &rows["data"];
            found |= d["channels"]
                .as_array()
                .ok_or(HandError::InvalidResponse)?
                .iter()
                .any(|x| x["displayName"] == channel);
            if found
                || d["total"]
                    .as_u64()
                    .is_some_and(|n| n <= offset as u64 + 100)
            {
                break;
            }
        }
        if !found {
            return Err(invalid("notification channel not found in bounded list"));
        }
        self.permit(&a, true).await?;
        {
            let mut attempts = self
                .test_attempts
                .lock()
                .map_err(|_| HandError::Configuration)?;
            let now = Instant::now();
            attempts.retain(|_, at| now.duration_since(*at) < Duration::from_secs(600));
            let key = (a.id.clone(), request_id.to_owned());
            if attempts.contains_key(&key) || attempts.len() >= 256 {
                return Err(invalid(
                    "duplicate test request or test deduplication capacity reached",
                ));
            }
            attempts.insert(key, now);
        }
        // Never replay even if upstream accepted the notification but the
        // response was lost. Return only acknowledgement/count, not payload.
        let v = c
            .json(
                Method::POST,
                &["api", "v2", "rules", "test"],
                &[],
                Some(&rule),
            )
            .await?;
        Ok(
            json!({"accepted":true,"request_id":request_id,"channel":channel,"alert_count":data(&v)?.get("alertCount")}),
        )
    }
}
fn test_rule(raw: &Value, channel: &str, request_id: &str) -> Result<Value, HandError> {
    let mut rule = serde_json::Map::new();
    for k in RULE_FIELDS {
        if let Some(v) = raw.get(*k) {
            rule.insert((*k).into(), v.clone());
        }
    }
    let mut rule = Value::Object(rule);
    if rule["schemaVersion"] != "v2alpha1"
        || rule["condition"]["thresholds"]["kind"] != "basic"
        || !rule["notificationSettings"].is_object()
    {
        return Err(invalid(
            "delivery test requires v2alpha1 basic thresholds; preview is available for other schemas",
        ));
    }
    rule["alert"] = json!(format!("Briareus test {request_id}"));
    rule["disabled"] = json!(true);
    rule["notificationSettings"]["usePolicy"] = json!(false);
    rule["notificationSettings"]["renotify"] = json!({"enabled":false});
    rule.as_object_mut().unwrap().remove("preferredChannels");
    let tiers = rule["condition"]["thresholds"]["spec"]
        .as_array_mut()
        .filter(|v| !v.is_empty() && v.len() <= 16)
        .ok_or_else(|| invalid("invalid direct-routing thresholds"))?;
    for tier in tiers {
        if !tier.is_object() {
            return Err(invalid("invalid threshold"));
        }
        tier["channels"] = json!([channel]);
    }
    bounded_rule(&rule)?;
    Ok(rule)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mutation_ack_rejects_logical_errors_and_unconfirmed_responses() {
        assert!(mutation_ack(200, &json!({"status":"success","data":{}}), false).is_ok());
        assert!(mutation_ack(201, &json!({"status":"success","data":{}}), false).is_ok());
        assert!(mutation_ack(204, &json!({}), true).is_ok());
        assert!(mutation_ack(204, &json!({}), false).is_err());
        assert!(mutation_ack(200, &json!({}), true).is_err());
        assert!(
            mutation_ack(
                200,
                &json!({"status":"error","error":{"message":"private"}}),
                false
            )
            .is_err()
        );
        assert!(
            mutation_ack(
                200,
                &json!({"status":"success","error":{"message":"private"}}),
                true
            )
            .is_err()
        );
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
    #[test]
    fn response_removes_secret_fields() {
        let r=project_rule(&json!({"id":"x","condition":{"query":"safe","token":"secret"},"source":"https://secret","unknown":"secret"})).unwrap();
        assert_eq!(r["condition"]["query"], "safe");
        assert!(!r.to_string().contains("secret"));
    }
}
