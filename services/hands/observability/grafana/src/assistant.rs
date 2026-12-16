//! Same-origin A2A transport. Assistant may delegate writes; never retry a submission.
use crate::grafana::{GrafanaApi, invalid};
use briareus_hand_core::{AccountDirectory, HandError};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AskAssistant {
    #[serde(rename = "account_id")]
    pub account_id: String,
    prompt: String,
    context_id: Option<String>,
    #[serde(default)]
    confirm: bool,
}
#[derive(Default)]
struct Reply {
    texts: Vec<String>,
    context: Option<String>,
    task: Option<String>,
    bytes: usize,
}

const ASSISTANT_SSE_ROUTE: &[&str] = &[
    "api",
    "plugins",
    "grafana-assistant-app",
    "resources",
    "api",
    "v1",
    "a2a",
    "agents",
    "grafana_assistant_api",
];
const ASSISTANT_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

impl AskAssistant {
    fn validate(&self) -> Result<(), HandError> {
        if self.prompt.trim().is_empty()
            || self.prompt.len() > 16384
            || self.context_id.as_ref().is_some_and(|id| {
                id.is_empty() || id.len() > 256 || id.chars().any(char::is_control)
            })
        {
            return Err(invalid("invalid prompt or context ID"));
        }
        Ok(())
    }

    fn request(&self) -> (String, Value) {
        let id = Uuid::new_v4().to_string();
        let mut params = json!({
            "message":{
                "kind":"message", "role":"user",
                "parts":[{"kind":"text","text":self.prompt}],
                "messageId":Uuid::new_v4().to_string(),
            },
        });
        if let Some(context) = &self.context_id {
            params["contextId"] = json!(context);
        }
        (
            id.clone(),
            json!({
                "jsonrpc":"2.0","id":id,"method":"message/stream","params":params,
            }),
        )
    }
}

fn assistant_terminal_state(state: Option<&str>) -> Result<bool, HandError> {
    match state {
        Some("completed") => Ok(true),
        Some(
            "failed" | "canceled" | "timeout" | "rejected" | "input-required" | "auth-required",
        ) => Err(invalid(
            "Assistant task did not complete successfully; do not retry automatically",
        )),
        _ => Ok(false),
    }
}

fn assistant_event(data: &str, request_id: &str) -> Result<Value, HandError> {
    let envelope: Value = serde_json::from_str(data).map_err(|_| HandError::InvalidResponse)?;
    if envelope["id"].as_str().is_some_and(|id| id != request_id) || !envelope["error"].is_null() {
        return Err(HandError::InvalidResponse);
    }
    Ok(envelope)
}

impl Reply {
    fn identifier(slot: &mut Option<String>, v: &Value) -> Result<(), HandError> {
        if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
            if s.len() > 256
                || s.chars().any(char::is_control)
                || slot.as_ref().is_some_and(|old| old != s)
            {
                return Err(HandError::InvalidResponse);
            }
            *slot = Some(s.to_owned());
        }
        Ok(())
    }
    fn append_assistant_text(&mut self, part: &Value) -> Result<(), HandError> {
        let text = part["text"].as_str().ok_or(HandError::InvalidResponse)?;
        self.bytes = self
            .bytes
            .checked_add(text.len() + 1)
            .ok_or(HandError::InvalidResponse)?;
        if self.bytes > 1024 * 1024 {
            return Err(HandError::InvalidResponse);
        }
        if !text.is_empty() {
            self.texts.push(text.to_owned());
        }
        Ok(())
    }

    fn artifact(&mut self, artifact: &Value) -> Result<(), HandError> {
        if artifact["name"] != "step.message" {
            return Ok(());
        }
        for part in artifact["parts"].as_array().into_iter().flatten() {
            if part["kind"] == "text" {
                self.append_assistant_text(part)?;
            }
        }
        Ok(())
    }
    fn task_identity(&mut self, result: &Value) -> Result<(), HandError> {
        Self::identifier(&mut self.context, &result["contextId"])?;
        let task = if result["kind"] == "task" {
            &result["id"]
        } else {
            &result["taskId"]
        };
        Self::identifier(&mut self.task, task)
    }

    fn collect_artifacts(&mut self, result: &Value) -> Result<(), HandError> {
        if result["kind"] == "artifact-update" {
            self.artifact(&result["artifact"])?;
        }
        if result["kind"] == "task" && self.texts.is_empty() {
            for artifact in result["artifacts"].as_array().into_iter().flatten() {
                self.artifact(artifact)?;
            }
        }
        Ok(())
    }

    fn event(&mut self, data: &str, request_id: &str) -> Result<bool, HandError> {
        let envelope = assistant_event(data, request_id)?;
        let result = &envelope["result"];
        if !matches!(
            result["kind"].as_str(),
            Some("artifact-update" | "status-update" | "task")
        ) {
            return Ok(false);
        }
        self.task_identity(result)?;
        self.collect_artifacts(result)?;
        assistant_terminal_state(result["status"]["state"].as_str())
    }
}
fn assistant_response(reply: Reply) -> Value {
    json!({
        "response":reply.texts.join("\n"),
        "contextId":reply.context,
        "taskId":reply.task,
    })
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn ask_assistant(&self, input: &AskAssistant) -> Result<Value, HandError> {
        // A2A requests may initiate writes: require explicit authorization, never retry.
        self.authorize_write(input.confirm)?;
        input.validate()?;
        let (id, payload) = input.request();
        let mut reply = Reply {
            context: input.context_id.clone(),
            ..Default::default()
        };
        self.assistant_client(&input.account_id)
            .await?
            .post_sse(
                ASSISTANT_SSE_ROUTE,
                &payload,
                ASSISTANT_REQUEST_TIMEOUT,
                |event| reply.event(event, &id),
            )
            .await?;
        Ok(assistant_response(reply))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_and_identity() {
        let mut reply = Reply::default();
        let artifact = r#"{"result":{"kind":"artifact-update","taskId":"t","contextId":"c","artifact":{"name":"step.message","parts":[{"kind":"text","text":"ok"}]}}}"#;
        let completed = r#"{"result":{"kind":"status-update","taskId":"t","contextId":"c","status":{"state":"completed"}}}"#;
        assert!(!reply.event(artifact, "req").unwrap());
        assert!(reply.event(completed, "req").unwrap());
        let response = assistant_response(reply);
        assert_eq!(response["response"], "ok");
        assert_eq!(response["contextId"], "c");
        assert_eq!(response["taskId"], "t");
    }

    #[test]
    fn assistant_artifact_text_is_bounded() {
        let mut reply = Reply::default();
        let artifact = json!({
            "name":"step.message",
            "parts":[{"kind":"text","text":"x".repeat(1024 * 1024)}],
        });
        assert!(reply.artifact(&artifact).is_err());
        assert!(reply.texts.is_empty());
    }

    #[test]
    fn assistant_rejects_mismatched_response_identity_and_failed_terminal_states() {
        let wrong_id = r#"{"id":"other","result":{"kind":"status-update"}}"#;
        assert!(assistant_event(wrong_id, "expected").is_err());
        let provider_error = r#"{"id":"expected","error":{"code":-32000}}"#;
        assert!(assistant_event(provider_error, "expected").is_err());
        for state in [
            "failed",
            "canceled",
            "timeout",
            "rejected",
            "input-required",
            "auth-required",
        ] {
            assert!(assistant_terminal_state(Some(state)).is_err());
        }
    }

    #[test]
    fn assistant_wire_request_is_explicitly_bounded_and_context_scoped() {
        let input: AskAssistant = serde_json::from_value(json!({
            "account_id":"account","prompt":"Summarize incident",
            "contextId":"known-context","confirm":true,
        }))
        .unwrap();
        input.validate().unwrap();
        let (id, request) = input.request();
        assert_eq!(request["id"], id);
        assert_eq!(request["method"], "message/stream");
        assert_eq!(request["params"]["contextId"], "known-context");
        assert_ne!(request["params"]["message"]["messageId"], id);
    }
}
