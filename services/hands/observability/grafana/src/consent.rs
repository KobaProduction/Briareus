//! One-operation MCP write consent. No cross-caller or persisted grants.
//! A user approving one exact call never authorizes other tools, accounts or args.
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ElicitRequest,
        ElicitRequestParams, ElicitResult, ElicitationAction, InputRequest, InputRequests,
        InputRequiredResult, MetaObject, ProtocolVersion,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;

const MAX_PENDING: usize = 128;
const PENDING_TTL: Duration = Duration::from_secs(90);
const MAX_ARGS_BYTES: usize = 2 * 1024 * 1024;
const MAX_APP_ARGS_BYTES: usize = 64 * 1024;
const APP_PENDING_TTL: Duration = Duration::from_secs(5 * 60);
pub(crate) const APPROVAL_URI: &str = "ui://grafana/approval.html";
pub(crate) const APPROVAL_TOOL: &str = "grafana_finish_approval";

#[derive(Clone, Default)]
pub(crate) struct ConsentChallenges {
    pending: Arc<Mutex<HashMap<String, Challenge>>>,
}
struct Challenge {
    digest: [u8; 32],
    expires: Instant,
    // Only the app approval path retains an executable request. Form
    // elicitation keeps only the digest and must be resumed by its caller.
    app_request: Option<CallToolRequestParams>,
    revision: i32,
}
pub(crate) enum Decision {
    Approved,
    Pending(CallToolResponse),
    Denied(&'static str),
}
fn digest(request: &CallToolRequestParams, revision: i32) -> Option<[u8; 32]> {
    let raw = serde_json::to_vec(&json!({
        "name":request.name, "arguments":request.arguments, "revision":revision
    }))
    .ok()?;
    (raw.len() <= MAX_ARGS_BYTES).then(|| Sha256::digest(raw).into())
}
fn approval_confirmed(result: &ElicitResult) -> bool {
    result.action == ElicitationAction::Accept
        && result
            .content
            .as_ref()
            .and_then(|v| v.get("approved"))
            .and_then(Value::as_bool)
            == Some(true)
}
// Show a bounded, allowlisted target preview without copying raw mutation
// payloads, query text, credentials, or arbitrary nested JSON into the UI.
fn approval_preview(request: &CallToolRequestParams) -> Vec<Value> {
    let Some(args) = request.arguments.as_ref() else {
        return Vec::new();
    };
    let mut fields = Vec::new();
    let mut add = |label: &str, value: Option<&Value>| {
        if fields.len() >= 8 {
            return;
        }
        let text = match value {
            Some(Value::String(s)) => s.chars().filter(|c| !c.is_control()).take(96).collect(),
            Some(Value::Bool(v)) => {
                if *v {
                    "да".to_owned()
                } else {
                    "нет".to_owned()
                }
            }
            Some(Value::Number(v)) => v.to_string(),
            _ => String::new(),
        };
        if !text.trim().is_empty() {
            fields.push(json!({"label":label,"value":text}));
        }
    };
    for (key, label) in [
        ("title", "Название"),
        ("uid", "UID"),
        ("dashboardUid", "UID дашборда"),
        ("folderUid", "Папка"),
        ("datasourceUid", "Источник данных"),
        ("ruleUid", "Правило"),
        ("name", "Имя"),
        ("id", "ID"),
        ("expectedResourceVersion", "Версия"),
        ("overwrite", "Перезапись"),
    ] {
        add(label, args.get(key));
    }
    if let Some(dashboard) = args.get("dashboard").and_then(Value::as_object) {
        add("Дашборд", dashboard.get("title"));
        add("UID дашборда", dashboard.get("uid"));
    }
    for key in ["patches", "jsonPathPatches", "operations"] {
        if let Some(changes) = args.get(key).and_then(Value::as_array) {
            add("Количество изменений", Some(&json!(changes.len())));
            break;
        }
    }
    fields
}

/// Project a bounded account identifier consistently across the agent
/// proposal, MCP form and MCP Apps card, without including other arguments.
fn approval_account_id(request: &CallToolRequestParams, missing: &str) -> String {
    request
        .arguments
        .as_ref()
        .and_then(|args| args.get("account_id"))
        .and_then(Value::as_str)
        .unwrap_or(missing)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect()
}

/// Describes a proposed inline decision, without authorizing or executing it.
/// A chat user turn has no trusted MCP actor/session attestation; it must
/// never be exchanged for a server-side write grant.
pub(crate) fn inline_proposal(
    request: &CallToolRequestParams,
    revision: i32,
    minutes: u16,
) -> CallToolResponse {
    let safe_account = approval_account_id(request, "");
    CallToolResponse::Complete(CallToolResult::structured(json!({
        "result": {
            "status":"approval_required",
            "approval_mode":"inline",
            "executed":false,
            "server_grant":false,
            "tool":request.name,
            "account_id":safe_account,
            "preview":approval_preview(request),
            "policy_revision":revision,
            "approval_minutes":minutes,
            "message":"Request a short inline user decision only for this write. A chat message does not grant the Hand permission to execute."
        }
    })))
}

fn consent_message(request: &CallToolRequestParams) -> String {
    let safe_account = approval_account_id(request, "unresolved");
    format!(
        "Allow this Grafana operation once? Tool: {}. Account ID: {}. Approval is limited to this exact operation and its arguments, not other modules or future calls.",
        request.name, safe_account
    )
}
impl ConsentChallenges {
    async fn issue(&self, request: &CallToolRequestParams, revision: i32) -> Option<String> {
        let digest = digest(request, revision)?;
        let mut pending = self.pending.lock().await;
        pending.retain(|_, entry| entry.expires > Instant::now());
        if pending.len() >= MAX_PENDING {
            return None;
        }
        let nonce = format!("grafana_{}", Uuid::new_v4().simple());
        pending.insert(
            nonce.clone(),
            Challenge {
                digest,
                expires: Instant::now() + PENDING_TTL,
                app_request: None,
                revision,
            },
        );
        Some(nonce)
    }
    async fn consume(&self, nonce: &str, request: &CallToolRequestParams, revision: i32) -> bool {
        if !nonce.starts_with("grafana_") || nonce.len() != 40 {
            return false;
        }
        let mut pending = self.pending.lock().await;
        let Some(challenge) = pending.remove(nonce) else {
            return false;
        };
        challenge.expires > Instant::now() && digest(request, revision) == Some(challenge.digest)
    }
    async fn resume(&self, request: &CallToolRequestParams, revision: i32) -> Decision {
        let (Some(nonce), Some(responses)) = (
            request.request_state.as_deref(),
            request.input_responses.as_ref(),
        ) else {
            return Decision::Denied("Incomplete Grafana approval response");
        };
        if !self.consume(nonce, request, revision).await {
            return Decision::Denied("Grafana approval expired, changed or already used");
        }
        let approved = responses.len() == 1
            && responses
                .get("approval")
                .and_then(|v| serde_json::from_value::<ElicitResult>(v.clone()).ok())
                .is_some_and(|result| approval_confirmed(&result));
        if approved {
            Decision::Approved
        } else {
            Decision::Denied("Grafana operation was not approved by the user")
        }
    }
    async fn request_modern(
        &self,
        request: &CallToolRequestParams,
        revision: i32,
        message: &str,
    ) -> Decision {
        let Some(nonce) = self.issue(request, revision).await else {
            return Decision::Denied("Grafana approval capacity exceeded; retry later");
        };
        let form: ElicitRequestParams = serde_json::from_value(json!({
            "mode":"form", "message":message,
            "requestedSchema":{"type":"object","properties":{"approved":{"type":"boolean","title":"Approve this one Grafana operation"}},"required":["approved"]}
        })).expect("fixed Grafana form schema");
        let mut requests = InputRequests::new();
        requests.insert(
            "approval".into(),
            InputRequest::Elicitation(ElicitRequest::new(form)),
        );
        Decision::Pending(CallToolResponse::InputRequired(InputRequiredResult::new(
            Some(requests),
            Some(nonce),
        )))
    }
    pub(crate) fn supports_apps(context: &RequestContext<RoleServer>) -> bool {
        context.client_capabilities().is_some_and(|caps| {
            caps.extensions
                .as_ref()
                .is_some_and(|ext| ext.contains_key("io.modelcontextprotocol/ui"))
        })
    }

    async fn request_app(&self, request: &CallToolRequestParams, revision: i32) -> Decision {
        // Bounded full-request storage and a widget-only nonce keep the
        // write intent out of the model's follow-up arguments.
        if !serde_json::to_vec(request).is_ok_and(|bytes| bytes.len() <= MAX_APP_ARGS_BYTES) {
            return Decision::Denied(
                "Grafana approval request is too large for an in-chat confirmation",
            );
        }
        let Some(nonce) = self.issue(request, revision).await else {
            return Decision::Denied("Grafana approval capacity exceeded; retry later");
        };
        let mut pending = self.pending.lock().await;
        let Some(entry) = pending.get_mut(&nonce) else {
            return Decision::Denied("Grafana approval unavailable");
        };
        entry.app_request = Some(request.clone());
        entry.expires = Instant::now() + APP_PENDING_TTL;
        let metadata = MetaObject(
            json!({
                "ui":{"resourceUri":APPROVAL_URI},
                "grafanaApproval":{"nonce":nonce,"preview":approval_preview(request)}
            })
            .as_object()
            .expect("fixed approval metadata")
            .clone(),
        );
        let safe_account = approval_account_id(request, "unresolved");
        let summary = json!({
            "status":"approval_required", "executed":false,
            "tool":request.name, "account_id":safe_account,
            "message":"Awaiting the user's decision in the Grafana approval card. No provider operation has executed."
        });
        Decision::Pending(CallToolResponse::Complete(
            CallToolResult::structured(json!({"result":summary})).with_meta(Some(metadata)),
        ))
    }

    pub(crate) async fn consume_app(&self, nonce: &str) -> Option<(CallToolRequestParams, i32)> {
        if !nonce.starts_with("grafana_") || nonce.len() != 40 {
            return None;
        }
        let mut pending = self.pending.lock().await;
        let entry = pending.remove(nonce)?;
        if entry.expires <= Instant::now() {
            return None;
        }
        let request = entry.app_request?;
        if digest(&request, entry.revision) != Some(entry.digest) {
            return None;
        }
        Some((request, entry.revision))
    }

    async fn request_legacy(context: &RequestContext<RoleServer>, message: &str) -> Decision {
        let form = serde_json::from_value(json!({
            "mode":"form", "message":message,
            "requestedSchema":{"type":"object","properties":{"approved":{"type":"boolean"}},"required":["approved"]}
        })).expect("fixed Grafana form schema");
        let response = context
            .peer
            .create_elicitation_with_timeout(form, Some(PENDING_TTL))
            .await;
        if response
            .ok()
            .is_some_and(|result| approval_confirmed(&result))
        {
            Decision::Approved
        } else {
            Decision::Denied("Grafana operation was not approved by the user")
        }
    }
    pub(crate) async fn check(
        &self,
        request: &CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        revision: i32,
        prefer_app: bool,
    ) -> Decision {
        // Ask + Inline keeps the native MCP Apps card when supported. Do not
        // replace it with an agent-message proposal or a form-only fallback.
        if prefer_app
            && Self::supports_apps(context)
            && request.request_state.is_none()
            && request.input_responses.is_none()
        {
            return self.request_app(request, revision).await;
        }
        let version = context.protocol_version();
        let capabilities = context.client_capabilities();
        // An in-band input_required response is not a request for ChatGPT's
        // native *tool-call* approval. On either protocol era, first verify
        // that this caller actually advertises MCP form elicitation. Without
        // this check, modern callers lacking it get a transport-level
        // UNAVAILABLE error rather than a standard, actionable tool denial.
        let form_supported = capabilities
            .as_ref()
            .and_then(|c| c.elicitation.as_ref())
            .is_some_and(|c| {
                version
                    .as_ref()
                    .is_some_and(|v| *v < ProtocolVersion::V_2025_11_25)
                    || c.form.is_some()
            });
        if !form_supported {
            if request.request_state.is_none()
                && request.input_responses.is_none()
                && Self::supports_apps(context)
            {
                return self.request_app(request, revision).await;
            }
            return Decision::Denied(
                "Grafana Ask requires MCP form elicitation, which this client does not advertise. ChatGPT's native write-tool confirmation is a separate client permission and cannot be verified as Grafana consent. The administrator may explicitly allow this operation in Briareus Control Panel if they trust the client's own write-approval controls.",
            );
        }
        if request.request_state.is_some() || request.input_responses.is_some() {
            return self.resume(request, revision).await;
        }
        let message = consent_message(request);
        if version.is_some_and(|v| v >= ProtocolVersion::V_2026_07_28) {
            self.request_modern(request, revision, &message).await
        } else {
            Self::request_legacy(context, &message).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approval_card_only_projects_non_secret_target_metadata() {
        let request = CallToolRequestParams::new("grafana_update_dashboard")
            .with_arguments(serde_json::from_value(json!({
                "account_id":"synthetic", "uid":"dashboard-42",
                "title":"Example dashboard", "credential":"secret-should-not-show",
                "password":"other-secret", "patches":[{"op":"replace","path":"$.panels[0]","value":"sensitive"}]
            })).unwrap());
        let preview = approval_preview(&request);
        let rendered = serde_json::to_string(&preview).unwrap();
        assert!(rendered.contains("Example dashboard"));
        assert!(rendered.contains("dashboard-42"));
        assert!(rendered.contains("Количество изменений"));
        assert!(!rendered.contains("secret-should-not-show"));
        assert!(!rendered.contains("other-secret"));
        assert!(!rendered.contains("sensitive"));
    }

    #[test]
    fn approval_surfaces_share_the_same_bounded_account_identifier() {
        let request = CallToolRequestParams::new("grafana_update_dashboard").with_arguments(
            serde_json::from_value(json!({
                "account_id":"account_name.42!@#$", "credential":"private-token"
            }))
            .unwrap(),
        );
        assert_eq!(approval_account_id(&request, ""), "account_name.42");
        assert_eq!(
            approval_account_id(&request, "unresolved"),
            "account_name.42"
        );
        assert!(consent_message(&request).contains("Account ID: account_name.42."));
        let CallToolResponse::Complete(result) = inline_proposal(&request, 4, 60) else {
            panic!("expected a completed inline proposal");
        };
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(
            value["structuredContent"]["result"]["account_id"],
            "account_name.42"
        );
        assert!(!value.to_string().contains("private-token"));
    }

    #[tokio::test]
    async fn app_completion_rejects_non_app_challenges_and_expiry() {
        let store = ConsentChallenges::default();
        let request = CallToolRequestParams::new("grafana_create_folder");
        let elicit_nonce = store.issue(&request, 8).await.unwrap();
        assert!(store.consume_app(&elicit_nonce).await.is_none());
        let nonce = store.issue(&request, 8).await.unwrap();
        {
            let mut pending = store.pending.lock().await;
            let challenge = pending.get_mut(&nonce).unwrap();
            challenge.app_request = Some(request);
            challenge.expires = Instant::now() - Duration::from_secs(1);
        }
        assert!(store.consume_app(&nonce).await.is_none());
        assert!(store.consume_app(&nonce).await.is_none());
    }

    #[tokio::test]
    async fn one_use_bound_to_exact_arguments_and_revision() {
        let store = ConsentChallenges::default();
        let mut request = CallToolRequestParams::new("grafana_update_dashboard");
        request.arguments =
            Some(serde_json::from_value(json!({"account_id":"first","title":"A"})).unwrap());
        let token = store.issue(&request, 7).await.unwrap();
        assert!(!store.consume(&token, &request, 8).await);
        assert!(!store.consume(&token, &request, 7).await);
        let next = store.issue(&request, 7).await.unwrap();
        let mut other = request.clone();
        other
            .arguments
            .as_mut()
            .unwrap()
            .insert("account_id".into(), json!("second"));
        assert!(!store.consume(&next, &other, 7).await);
        assert!(!store.consume(&next, &request, 7).await);
        let next = store.issue(&request, 7).await.unwrap();
        assert!(store.consume(&next, &request, 7).await);
        assert!(!store.consume(&next, &request, 7).await);
    }
}
