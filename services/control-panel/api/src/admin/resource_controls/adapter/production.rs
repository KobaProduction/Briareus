//! Opt-in executable bridge. An independent publisher and runtime observer
//! must be separately provisioned; no credentials or executable host transport.
mod config;
#[cfg(test)]
mod tests;
mod transport;
mod wire;

use super::super::chromium_plan::{Site, Source, reviewed_shape};
use super::owner::{Change, ChromiumAuthority, Previous, RuntimeObservation, serve_chromium_owner};
use super::wire::{Request, valid_git_oid};
use crate::admin::ApiError;
use config::Config;
use jsonwebtoken::EncodingKey;
use std::sync::Arc;
use transport::Port;
use wire::*;

#[derive(Clone)]
struct Provisioned {
    cfg: Config,
    owner_sign: Arc<EncodingKey>,
    publisher: Port,
    observer: Port,
}

impl ChromiumAuthority for Provisioned {
    async fn observe(&self, site: Site) -> Result<RuntimeObservation, ApiError> {
        self.require_site(site)?;
        let scope = Scope::for_site(site);
        let source = self.publisher_state(&scope).await?;
        let runtime = self
            .observer
            .query::<ObserverView>(
                &self.owner_sign,
                &self.cfg.node,
                &Query::Observe {
                    scope: scope.clone(),
                    head: source.head.clone(),
                },
            )
            .await
            .ok();
        Ok(self.join(source, runtime))
    }
    async fn commit(&self, plan: Change) -> Result<Previous, ApiError> {
        self.recheck(&plan).await?;
        let expected = to_public_intent(&plan);
        let scope = Scope::for_site(plan.site);
        let args = commit_args(scope.clone(), plan);
        let response = self
            .publisher
            .query::<Written>(&self.owner_sign, &self.cfg.node, &args)
            .await?;
        if response.scope != scope {
            return Err(ApiError::unavailable());
        }
        response.receipt.verify(&expected).map(recorded)
    }
}
impl Provisioned {
    async fn recheck(&self, plan: &Change) -> Result<(), ApiError> {
        let snapshot = self.observe(plan.site).await?;
        let Some(observation) = snapshot.current.as_ref() else {
            return Err(ApiError::unavailable());
        };
        if !snapshot.eligible
            || !observation.healthy
            || snapshot.source.current != observation.limits
        {
            return Err(ApiError::unavailable());
        }
        verify_fence(plan, &snapshot, &observation.container_id)
    }
    fn require_site(&self, site: Site) -> Result<(), ApiError> {
        if self.cfg.site() == site {
            Ok(())
        } else {
            Err(ApiError::unavailable())
        }
    }
    async fn publisher_state(&self, scope: &Scope) -> Result<PublisherView, ApiError> {
        let state = self
            .publisher
            .query::<PublisherView>(
                &self.owner_sign,
                &self.cfg.node,
                &Query::Source {
                    scope: scope.clone(),
                },
            )
            .await?;
        if &state.scope != scope
            || !valid_git_oid(&state.head)
            || !valid_git_oid(&state.source_deploy_commit)
            || state.compose.len() > 256_000
        {
            return Err(ApiError::unavailable());
        }
        Ok(state)
    }
    fn join(&self, p: PublisherView, o: Option<ObserverView>) -> RuntimeObservation {
        let shape = self.cfg.approved_shape;
        let capabilities = p.auto_deploy && p.exclusive_path && p.rollout_admitted;
        let canonical = reviewed_shape(&p.compose, &p.current) == Ok(shape);
        let current = readback(&p, o);
        let eligible =
            canonical && capabilities && p.current.validate().is_ok() && current.is_some();
        RuntimeObservation {
            eligible,
            source: Source {
                site: self.cfg.site(),
                approved_shape: shape,
                current: p.current,
            },
            head: p.head,
            compose: p.compose,
            applied: p.receipt.map(recorded),
            current,
        }
    }
}
fn verify_fence(
    plan: &Change,
    snapshot: &RuntimeObservation,
    container: &str,
) -> Result<(), ApiError> {
    let previous = snapshot.applied.as_ref().map(|p| p.revision);
    if snapshot.head != plan.expected_head
        || previous != plan.expected_previous_revision
        || container != plan.expected_runtime_container
    {
        return Err(ApiError::conflict(
            "resource source or runtime fence changed; reload",
        ));
    }
    Ok(())
}

fn readback(p: &PublisherView, o: Option<ObserverView>) -> Option<super::owner::Observation> {
    o.filter(|v| {
        v.scope == p.scope
            && v.requested_git_head == p.head
            && v.observation.deploy_commit == p.source_deploy_commit
            && v.observation.fresh()
    })
    .map(|v| observed(v.observation))
}
fn to_public_intent(plan: &Change) -> Request {
    Request::Submit {
        revision: plan.revision,
        actor: plan.actor.clone(),
        expected_head: plan.expected_head.clone(),
        limits: plan.limits.clone(),
    }
}
fn commit_args(scope: Scope, plan: Change) -> Query {
    Query::CompareWrite {
        scope,
        guard: Guard {
            expected_head: plan.expected_head,
            expected_previous_revision: plan.expected_previous_revision,
            expected_runtime_container: plan.expected_runtime_container,
        },
        desired: Desired {
            revision: plan.revision,
            actor: plan.actor,
            nonce: plan.nonce,
            limits: plan.limits,
        },
    }
}

pub async fn run_chromium_controller() -> anyhow::Result<()> {
    let Some(active) = config::active()? else {
        return Ok(());
    };
    let scope = active.authority.cfg.clone();
    let serving = serve_chromium_owner(
        active.listener,
        active.authority,
        scope.site(),
        scope.node,
        active.inbound,
    );
    tokio::select! {
        result=serving=>result?,
        result=shutdown_signal()=>result?,
    }
    drop(active.socket);
    Ok(())
}

async fn shutdown_signal() -> std::io::Result<()> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! { result=tokio::signal::ctrl_c()=>result, _=term.recv()=>Ok(()) }
}
