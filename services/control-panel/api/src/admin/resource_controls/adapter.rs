//! Restricted integration boundary. No generic host command, target address,
//! credential, file path, untyped manifest or deployment client belongs here.
use super::{model::Limits, targets::Target};
use crate::admin::ApiError;

pub(super) struct ApplyIntent<'a> {
    pub(super) node: &'a str,
    pub(super) target: Target,
    pub(super) revision: i32,
    pub(super) actor: &'a str,
    pub(super) limits: &'a Limits,
}

/// Acceptance is not an observation that the container now has these limits.
/// A future authorized writer must atomically fence the revision at the owner.
pub(super) trait ResourceWriter {
    async fn submit(&self, intent: ApplyIntent<'_>) -> Result<Accepted, ApiError>;
}

/// Reserved for a future writer's real correlation receipt; not a runtime status.
pub(super) struct Accepted {
    pub(super) receipt: String,
}

pub(super) struct Unconfigured;

impl ResourceWriter for Unconfigured {
    async fn submit(&self, intent: ApplyIntent<'_>) -> Result<Accepted, ApiError> {
        let _scope = (
            intent.node,
            intent.target.key(),
            intent.revision,
            intent.actor,
        );
        intent.limits.validate()?;
        Err(ApiError(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "No resource controller configured; running limits were not changed".into(),
        ))
    }
}
