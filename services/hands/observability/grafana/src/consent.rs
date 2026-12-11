//! One-operation MCP write consent. No cross-caller or persisted grants.
//! A user approving one exact call never authorizes other tools, accounts or args.
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, ElicitRequest, ElicitRequestParams, ElicitResult,
        ElicitationAction, InputRequest, InputRequests, InputRequiredResult, ProtocolVersion,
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

#[derive(Clone, Default)]
pub(crate) struct ConsentChallenges {
    pending: Arc<Mutex<HashMap<String, Challenge>>>,
}
struct Challenge {
    digest: [u8; 32],
    expires: Instant,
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
fn consent_message(request: &CallToolRequestParams) -> String {
    let account = request
        .arguments
        .as_ref()
        .and_then(|args| args.get("account_id"))
        .and_then(Value::as_str)
        .unwrap_or("unresolved");
    let safe_account = account
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect::<String>();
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
    ) -> Decision {
        if request.request_state.is_some() || request.input_responses.is_some() {
            return self.resume(request, revision).await;
        }
        let message = consent_message(request);
        if context
            .protocol_version()
            .is_some_and(|v| v >= ProtocolVersion::V_2026_07_28)
        {
            return self.request_modern(request, revision, &message).await;
        }
        if context
            .client_capabilities()
            .is_some_and(|c| c.elicitation.is_some())
        {
            return Self::request_legacy(context, &message).await;
        }
        Decision::Denied(
            "This MCP client does not support approval requests. Enable the write operation in Briareus Control Panel → Connections → Grafana",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
