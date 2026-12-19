use super::super::{
    model::{CurrentLimits, Limits},
    targets::Target,
};
use crate::admin::ApiError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(super) const PANEL: &str = "briareus-resource-panel-v1";
pub(super) const CONTROLLER: &str = "briareus-resource-controller-v1";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::admin::resource_controls) struct Binding {
    pub(in crate::admin::resource_controls) node: String,
    pub(in crate::admin::resource_controls) target: String,
    pub(in crate::admin::resource_controls) nonce: String,
}

impl Binding {
    pub(super) fn new(node: &str, target: Target) -> Self {
        Self {
            node: node.to_owned(),
            target: target.key().to_owned(),
            nonce: Uuid::new_v4().simple().to_string(),
        }
    }
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::admin::resource_controls) struct Envelope<T> {
    pub(in crate::admin::resource_controls) iss: String,
    pub(in crate::admin::resource_controls) aud: String,
    pub(in crate::admin::resource_controls) exp: u64,
    pub(in crate::admin::resource_controls) binding: Binding,
    pub(in crate::admin::resource_controls) data: T,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::admin::resource_controls) enum Request {
    State,
    Submit {
        revision: i32,
        actor: String,
        expected_head: String,
        limits: Limits,
    },
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::admin::resource_controls) struct Receipt {
    pub(in crate::admin::resource_controls) revision: i32,
    pub(in crate::admin::resource_controls) base_head: String,
    pub(in crate::admin::resource_controls) commit: String,
    pub(in crate::admin::resource_controls) limits: Limits,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::admin::resource_controls) struct Runtime {
    pub(in crate::admin::resource_controls) deploy_commit: String,
    pub(in crate::admin::resource_controls) container_id: String,
    pub(in crate::admin::resource_controls) sampled_at: u64,
    pub(in crate::admin::resource_controls) healthy: bool,
    pub(in crate::admin::resource_controls) limits: CurrentLimits,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::admin::resource_controls) struct ControlState {
    pub(in crate::admin::resource_controls) eligible: bool,
    pub(in crate::admin::resource_controls) head: String,
    pub(in crate::admin::resource_controls) receipt: Option<Receipt>,
    pub(in crate::admin::resource_controls) runtime: Option<Runtime>,
}

pub(in crate::admin::resource_controls) fn valid_git_oid(input: &str) -> bool {
    input.len() == 40
        && input.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
        && input.bytes().any(|c| c != b'0')
}

impl Runtime {
    pub(in crate::admin::resource_controls) fn fresh(&self) -> bool {
        let now: u64 = chrono::Utc::now()
            .timestamp()
            .try_into()
            .unwrap_or_default();
        valid_git_oid(&self.deploy_commit)
            && self.limits.validate().is_ok()
            && self.container_id.len() == 64
            && self
                .container_id
                .bytes()
                .all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
            && self.sampled_at <= now
            && now - self.sampled_at <= 60
    }
}
impl ControlState {
    pub(super) fn verified(self) -> Result<Self, ApiError> {
        if !valid_git_oid(&self.head)
            || self.receipt.as_ref().is_some_and(|r| !r.valid())
            || self
                .runtime
                .as_ref()
                .is_some_and(|r| !valid_git_oid(&r.deploy_commit))
        {
            return Err(ApiError::unavailable());
        }
        Ok(self)
    }
}
impl Receipt {
    fn valid(&self) -> bool {
        self.revision > 0
            && self.base_head != self.commit
            && valid_git_oid(&self.base_head)
            && valid_git_oid(&self.commit)
            && self.limits.validate().is_ok()
    }
    pub(super) fn verify(self, request: &Request) -> Result<Self, ApiError> {
        let Request::Submit {
            revision,
            expected_head,
            limits,
            ..
        } = request
        else {
            return Err(ApiError::unavailable());
        };
        if !self.valid()
            || self.revision != *revision
            || &self.base_head != expected_head
            || &self.limits != limits
        {
            return Err(ApiError::unavailable());
        }
        Ok(self)
    }
}
