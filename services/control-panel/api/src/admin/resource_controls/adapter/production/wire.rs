use super::super::super::{
    chromium_plan::Site,
    model::{CurrentLimits, Limits},
};
use super::super::{
    owner::{Observation, Previous},
    wire::{Receipt, Runtime},
};
use serde::{Deserialize, Serialize};

pub(super) const OWNER: &str = "briareus-chromium-resource-owner-v1";
pub(super) const PUBLISHER: &str = "briareus-chromium-gitops-publisher-v1";
pub(super) const OBSERVER: &str = "briareus-chromium-runtime-observer-v1";
const REPOSITORY: &str = "ArthurKoba/infrastructure";
const REF: &str = "refs/heads/main";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    pub(super) repository: String,
    pub(super) reference: String,
    pub(super) path: String,
}
impl Scope {
    pub(super) fn for_site(site: Site) -> Self {
        Self {
            repository: REPOSITORY.into(),
            reference: REF.into(),
            path: site.path().into(),
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PublisherView {
    pub(super) scope: Scope,
    pub(super) head: String,
    pub(super) source_deploy_commit: String,
    pub(super) compose: String,
    pub(super) current: CurrentLimits,
    pub(super) receipt: Option<Receipt>,
    pub(super) exclusive_path: bool,
    pub(super) auto_deploy: bool,
    pub(super) rollout_admitted: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ObserverView {
    pub(super) scope: Scope,
    pub(super) requested_git_head: String,
    pub(super) observation: Runtime,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Query {
    Source {
        scope: Scope,
    },
    Observe {
        scope: Scope,
        head: String,
    },
    CompareWrite {
        scope: Scope,
        guard: Guard,
        desired: Desired,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Guard {
    pub(super) expected_head: String,
    pub(super) expected_previous_revision: Option<i32>,
    pub(super) expected_runtime_container: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Desired {
    pub(super) revision: i32,
    pub(super) actor: String,
    pub(super) nonce: String,
    pub(super) limits: Limits,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Written {
    pub(super) scope: Scope,
    pub(super) receipt: Receipt,
}
pub(super) fn recorded(value: Receipt) -> Previous {
    Previous {
        revision: value.revision,
        base_head: value.base_head,
        commit: value.commit,
        limits: value.limits,
    }
}
pub(super) fn observed(value: Runtime) -> Observation {
    Observation {
        deploy_commit: value.deploy_commit,
        container_id: value.container_id,
        healthy: value.healthy,
        sampled_at: value.sampled_at,
        limits: value.limits,
    }
}
