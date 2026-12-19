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
    let detail: GatewayCallDetail = read_json_limited(response, 65_536).await?;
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
