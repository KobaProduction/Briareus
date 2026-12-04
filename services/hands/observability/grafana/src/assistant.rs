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
    fn artifact(&mut self, a: &Value) -> Result<(), HandError> {
        if a["name"] != "step.message" {
            return Ok(());
        }
        for p in a["parts"].as_array().into_iter().flatten() {
            if p["kind"] == "text" {
                let t = p["text"].as_str().ok_or(HandError::InvalidResponse)?;
                self.bytes = self
                    .bytes
                    .checked_add(t.len() + 1)
                    .ok_or(HandError::InvalidResponse)?;
                if self.bytes > 1024 * 1024 {
                    return Err(HandError::InvalidResponse);
                }
                if !t.is_empty() {
                    self.texts.push(t.to_owned());
                }
            }
        }
        Ok(())
    }
    fn event(&mut self, data: &str, request_id: &str) -> Result<bool, HandError> {
        let v: Value = serde_json::from_str(data).map_err(|_| HandError::InvalidResponse)?;
        if v["id"].as_str().is_some_and(|s| s != request_id) || !v["error"].is_null() {
            return Err(HandError::InvalidResponse);
        }
        let r = &v["result"];
        match r["kind"].as_str() {
            Some("artifact-update" | "status-update" | "task") => {}
            _ => return Ok(false),
        }
        Self::identifier(&mut self.context, &r["contextId"])?;
        Self::identifier(
            &mut self.task,
            if r["kind"] == "task" {
                &r["id"]
            } else {
                &r["taskId"]
            },
        )?;
        if r["kind"] == "artifact-update" {
            self.artifact(&r["artifact"])?;
        }
        if r["kind"] == "task" && self.texts.is_empty() {
            for a in r["artifacts"].as_array().into_iter().flatten() {
                self.artifact(a)?;
            }
        }
        match r["status"]["state"].as_str() {
            Some("completed") => Ok(true),
            Some(
                "failed" | "canceled" | "timeout" | "rejected" | "input-required" | "auth-required",
            ) => Err(invalid(
                "Assistant task did not complete successfully; do not retry automatically",
            )),
            _ => Ok(false),
        }
    }
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn ask_assistant(&self, p: &AskAssistant) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if p.prompt.trim().is_empty()
            || p.prompt.len() > 16384
            || p.context_id
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
        {
            return Err(invalid("invalid prompt or context ID"));
        }
        let id = Uuid::new_v4().to_string();
        let mut params = json!({"message":{"kind":"message","role":"user","parts":[{"kind":"text","text":p.prompt}],"messageId":Uuid::new_v4().to_string()}});
        if let Some(c) = &p.context_id {
            params["contextId"] = json!(c);
        }
        let payload = json!({"jsonrpc":"2.0","id":id,"method":"message/stream","params":params});
        let mut reply = Reply {
            context: p.context_id.clone(),
            ..Default::default()
        };
        let client = self.assistant_client(&p.account_id).await?;
        client
            .post_sse(
                &[
                    "api",
                    "plugins",
                    "grafana-assistant-app",
                    "resources",
                    "api",
                    "v1",
                    "a2a",
                    "agents",
                    "grafana_assistant_api",
                ],
                &payload,
                Duration::from_secs(300),
                |data| reply.event(data, &id),
            )
            .await?;
        Ok(json!({"response":reply.texts.join("\n"),"contextId":reply.context,"taskId":reply.task}))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_and_identity() {
        let mut r = Reply::default();
        assert!(!r.event(r#"{"result":{"kind":"artifact-update","taskId":"t","contextId":"c","artifact":{"name":"step.message","parts":[{"kind":"text","text":"ok"}]}}}"#,"req").unwrap());
        assert!(r.event(r#"{"result":{"kind":"status-update","taskId":"t","contextId":"c","status":{"state":"completed"}}}"#,"req").unwrap());
        assert_eq!(r.texts, vec!["ok"]);
        assert!(r.event(r#"{"result":{"kind":"status-update","taskId":"other","status":{"state":"completed"}}}"#,"req").is_err());
    }
}
