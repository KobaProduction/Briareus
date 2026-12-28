//! Restricted detail reader: never include bodies in the node-wide recent list or event bus.
use super::audit_actors::CallActor;
use super::{GatewayIdentity, IdentityError, VerifyRequest, read_json_limited};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum CallPart {
    Recorded { filtered: bool, value: Value },
    NotRecorded {},
    Unavailable {},
    Omitted {},
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayCallDetail {
    version: u8,
    id: u64,
    node: String,
    #[serde(default)]
    actor: Option<CallActor>,
    request: CallPart,
    response: CallPart,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<CallSummary>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CallSummary {
    id: u64,
    service: String,
    tool: Option<String>,
    occurred_at_ms: u64,
    phase: String,
    http_status: Option<u16>,
    mcp_outcome: Option<String>,
    duration_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    span_id: Option<String>,
}

impl CallPart {
    fn safe(&self) -> bool {
        !matches!(
            self,
            Self::Recorded {
                filtered: false,
                ..
            }
        )
    }
}

fn valid_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}

impl CallSummary {
    fn valid_context(&self) -> bool {
        let session = self.session_label.as_deref().is_none_or(|s| {
            s.strip_prefix("session-")
                .is_some_and(|id| valid_hex(id, 32))
        });
        session
            && match (&self.trace_id, &self.span_id) {
                (None, None) => true,
                (Some(trace), Some(span)) => valid_hex(trace, 32) && valid_hex(span, 16),
                _ => false,
            }
    }

    fn valid(&self, id: u64) -> bool {
        self.id == id
            && self.valid_context()
            && self.service.len() <= 96
            && self.tool.as_ref().is_none_or(|tool| tool.len() <= 128)
            && matches!(
                self.phase.as_str(),
                "processing" | "finished" | "interrupted"
            )
            && self.mcp_outcome.as_ref().is_none_or(|outcome| {
                matches!(
                    outcome.as_str(),
                    "succeeded" | "tool_error" | "rpc_error" | "unknown" | "interrupted"
                )
            })
            && self
                .duration_ms
                .is_none_or(|duration| duration.is_finite() && duration >= 0.0)
    }
}

impl GatewayCallDetail {
    fn valid(&self, id: u64, node: &str) -> bool {
        self.version == 1
            && self.node == node
            && !node.is_empty()
            && self.id == id
            && self.actor.as_ref().is_none_or(CallActor::valid)
            && self.request.safe()
            && self.response.safe()
            && self.signature.as_ref().is_none_or(|s| s.len() <= 2048)
            && self
                .summary
                .as_ref()
                .is_none_or(|summary| summary.valid(id))
    }
}

impl GatewayIdentity {
    /// The original verified credential goes only to the same pinned Gateway as
    /// identity verification (fixed Host, private service auth, no redirects/proxy).
    /// Gateway verifies node membership again. The selected node comes from its pinned metadata.
    pub async fn audit_detail(
        &self,
        id: u64,
        token: &str,
    ) -> Result<Option<GatewayCallDetail>, IdentityError> {
        let mut target = self.audit_url("/internal/audit/v1/detail")?;
        target
            .query_pairs_mut()
            .append_pair("id", &id.to_string())
            .append_pair("node", self.node_id());
        let res = self
            .http
            .post(target)
            .json(&VerifyRequest { token })
            .send()
            .await
            .map_err(|_| IdentityError::Unavailable)?;
        match res.status() {
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => Ok(None),
            StatusCode::OK => read_detail(res, id, self.node_id()).await.map(Some),
            _ => Err(IdentityError::Unavailable),
        }
    }
}

async fn read_detail(
    response: reqwest::Response,
    id: u64,
    node: &str,
) -> Result<GatewayCallDetail, IdentityError> {
    let detail: GatewayCallDetail = read_json_limited(response, 8 * 1024 * 1024).await?;
    detail
        .valid(id, node)
        .then_some(detail)
        .ok_or(IdentityError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        json!({"version":1,"node":"node","id":0,"actor":null,"request":{"state":"recorded","filtered":true,"value":null},
              "response":{"state":"not_recorded"}})
    }

    #[test]
    fn private_detail_accepts_durable_summary_without_exposing_unclassified_fields() {
        let mut detail = fixture();
        detail["summary"] = json!({
            "id":0,"service":"server","tool":"terminal_exec","occurred_at_ms":123,
            "phase":"finished","http_status":200,"mcp_outcome":"succeeded","duration_ms":12.0
        });
        let parsed: GatewayCallDetail = serde_json::from_value(detail.clone()).unwrap();
        assert!(parsed.valid(0, "node"));
        assert_eq!(serde_json::to_value(parsed).unwrap(), detail);
        detail["summary"]["session_label"] = json!("session-0123456789abcdef0123456789abcdef");
        detail["summary"]["trace_id"] = json!("abcdef0123456789abcdef0123456789");
        check_trace_and_session(&mut detail);
    }

    fn valid(d: &Value) -> bool {
        serde_json::from_value::<GatewayCallDetail>(d.clone())
            .unwrap()
            .valid(0, "node")
    }

    fn check_trace_and_session(detail: &mut Value) {
        assert!(!valid(detail));
        detail["summary"]["span_id"] = json!("0123456789abcdef");
        assert!(valid(detail));
        detail["summary"]["session_label"] = json!("raw-session");
        assert!(!valid(detail));
        detail["summary"]
            .as_object_mut()
            .unwrap()
            .remove("session_label");
        detail["summary"]["id"] = json!(1);
        assert!(!valid(detail));
    }

    #[test]
    fn exact_record_preserves_null_and_never_relays_unclassified_fields() {
        let detail: GatewayCallDetail = serde_json::from_value(fixture()).unwrap();
        assert!(detail.valid(0, "node"));
        assert!(!detail.valid(0, "other"));
        assert!(!detail.valid(1, "node"));
        assert_eq!(serde_json::to_value(detail).unwrap(), fixture());
        for invalid in [
            json!({"state":"omitted","value":"synthetic"}),
            json!({"state":"recorded"}),
        ] {
            let mut item = fixture();
            item["request"] = invalid;
            assert!(serde_json::from_value::<GatewayCallDetail>(item).is_err());
        }
    }
}
