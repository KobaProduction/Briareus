//! Private apply adapter, with no Docker socket, shell access, or Git credentials.
mod auth;
mod client;
pub mod owner;
pub mod production;
#[cfg(test)]
mod tests;
mod wire;

use super::{model::Limits, targets::Target};
use crate::admin::ApiError;
pub(super) use client::Controller;
pub(super) use wire::{ControlState, Receipt, valid_git_oid};

pub(super) struct ApplyIntent<'a> {
    pub(super) node: &'a str,
    pub(super) target: Target,
    pub(super) revision: i32,
    pub(super) actor: &'a str,
    pub(super) expected_head: &'a str,
    pub(super) limits: &'a Limits,
}

pub(super) async fn submit(
    controller: Option<&Controller>,
    intent: ApplyIntent<'_>,
) -> Result<Receipt, ApiError> {
    intent.limits.validate()?;
    if !valid_git_oid(intent.expected_head) || intent.revision <= 0 || intent.actor.is_empty() {
        return Err(ApiError::validation("invalid resource apply request"));
    }
    let Some(controller) = controller else {
        return Err(ApiError::unavailable());
    };
    controller.submit(intent).await
}
