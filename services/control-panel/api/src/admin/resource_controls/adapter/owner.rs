//! Private UNIX-only controller. Repository ownership and independent runtime
//! observations are admitted by the deployment owner's typed authority, never the Panel.
use super::super::{
    chromium_plan::{self, Site, Source},
    model::{CurrentLimits, Limits},
};
use super::{
    auth::{seal, verify},
    wire::*,
};
use crate::admin::ApiError;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
};
use jsonwebtoken::{DecodingKey, EncodingKey};
use std::future::Future;

#[derive(Clone)]
struct Owner<A> {
    authority: A,
    site: Site,
    node: String,
    read: DecodingKey,
    write: EncodingKey,
}

pub struct RuntimeObservation {
    /// Exclusive source binding, native autodeploy and a held rollout admission gate.
    pub eligible: bool,
    pub source: Source,
    pub head: String,
    pub compose: String,
    pub applied: Option<Previous>,
    pub current: Option<Observation>,
}
#[derive(Clone, Debug)]
pub struct Previous {
    pub revision: i32,
    pub base_head: String,
    pub commit: String,
    pub limits: Limits,
}
#[derive(Clone, Debug)]
pub struct Observation {
    pub deploy_commit: String,
    pub container_id: String,
    pub healthy: bool,
    pub sampled_at: u64,
    pub limits: CurrentLimits,
}

/// Provisioned by the release owner. The implementation must CAS the full
/// branch head AND the last admitted revision, validate the active deployment
/// fence, and persist the audit record. Never
/// expose a generic Git transport or move credentials into the Panel.
pub trait ChromiumAuthority: Clone + Send + Sync + 'static {
    fn observe(
        &self,
        site: Site,
    ) -> impl Future<Output = Result<RuntimeObservation, ApiError>> + Send;
    fn commit(&self, plan: Change) -> impl Future<Output = Result<Previous, ApiError>> + Send;
}

/// Content is a verified candidate for exactly one fixed Chromium path.
pub struct Change {
    pub site: Site,
    pub expected_head: String,
    pub expected_previous_revision: Option<i32>,
    /// A change in the bound runtime generation invalidates this submission.
    pub expected_runtime_container: String,
    pub revision: i32,
    pub actor: String,
    pub nonce: String,
    pub limits: Limits,
    pub contents: String,
}

pub struct OwnerKeys {
    pub panel_verify: DecodingKey,
    pub controller_sign: EncodingKey,
}
pub async fn serve_chromium_owner<A: ChromiumAuthority>(
    listener: tokio::net::UnixListener,
    authority: A,
    site: Site,
    node: String,
    keys: OwnerKeys,
) -> std::io::Result<()> {
    axum::serve(
        listener,
        owner_router(Owner {
            authority,
            site,
            node,
            read: keys.panel_verify,
            write: keys.controller_sign,
        }),
    )
    .await
}

fn owner_router<A: ChromiumAuthority>(owner: Owner<A>) -> Router {
    Router::new()
        .route("/v1/resources", post(guard::<A>))
        .layer(DefaultBodyLimit::max(8192))
        .with_state(owner)
}

async fn guard<A: ChromiumAuthority>(
    State(owner): State<Owner<A>>,
    Json(token): Json<String>,
) -> Result<Json<String>, ApiError> {
    let request = authorize(&owner, &token)?;
    let snapshot = owner.authority.observe(owner.site).await?;
    if snapshot.source.site != owner.site || !valid_git_oid(&snapshot.head) {
        return Err(ApiError::unavailable());
    }
    let binding = request.binding.clone();
    let data = match &request.data {
        Request::State => reply_state(snapshot),
        Request::Submit { .. } => serde_json::to_value(commit(&owner, request, snapshot).await?),
    }
    .map_err(|_| ApiError::unavailable())?;
    seal(&owner.write, CONTROLLER, PANEL, binding, data).map(Json)
}

fn authorize<A: ChromiumAuthority>(
    owner: &Owner<A>,
    token: &str,
) -> Result<Envelope<Request>, ApiError> {
    let request = verify::<Request>(&owner.read, PANEL, CONTROLLER, token).map_err(|_| {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid controller session".into(),
        )
    })?;
    let b = &request.binding;
    if b.node != owner.node
        || b.target != "provider-chromium"
        || uuid::Uuid::parse_str(&b.nonce).is_err()
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "scope denied".into()));
    }
    Ok(request)
}

fn eligible(s: &RuntimeObservation) -> bool {
    s.eligible
        && s.current.as_ref().is_some_and(|o| {
            o.healthy
                && runtime(o).fresh()
                && o.limits == s.source.current
                && s.applied
                    .as_ref()
                    .is_none_or(|r| r.commit == o.deploy_commit)
        })
        && chromium_plan::reviewed_shape(&s.compose, &s.source.current)
            == Ok(s.source.approved_shape)
}

fn reply_state(snapshot: RuntimeObservation) -> Result<serde_json::Value, serde_json::Error> {
    let ready = eligible(&snapshot);
    serde_json::to_value(ControlState {
        eligible: ready,
        head: snapshot.head,
        receipt: snapshot.applied.map(to_receipt),
        runtime: snapshot.current.as_ref().map(runtime),
    })
}

fn runtime(value: &Observation) -> Runtime {
    Runtime {
        deploy_commit: value.deploy_commit.clone(),
        container_id: value.container_id.clone(),
        sampled_at: value.sampled_at,
        healthy: value.healthy,
        limits: value.limits.clone(),
    }
}

fn to_receipt(value: Previous) -> Receipt {
    Receipt {
        revision: value.revision,
        base_head: value.base_head,
        commit: value.commit,
        limits: value.limits,
    }
}

async fn commit<A: ChromiumAuthority>(
    owner: &Owner<A>,
    request: Envelope<Request>,
    snapshot: RuntimeObservation,
) -> Result<Receipt, ApiError> {
    let plan = plan(request.binding.nonce, &request.data, &snapshot)?;
    let submitted = owner.authority.commit(plan).await?;
    to_receipt(submitted).verify(&request.data)
}

fn plan(nonce: String, request: &Request, s: &RuntimeObservation) -> Result<Change, ApiError> {
    let candidate = pending(request)?;
    if !eligible(s) {
        return Err(ApiError::unavailable());
    }
    validate_change(s, candidate.revision, candidate.actor, candidate.head)?;
    let contents = chromium_plan::patch(&s.source, &s.compose, candidate.limits).map_err(|_| {
        ApiError::conflict("resource source changed or requested limits match current limits")
    })?;
    let instance = s
        .current
        .as_ref()
        .map(|o| o.container_id.clone())
        .ok_or_else(ApiError::unavailable)?;
    Ok(change(s, candidate, nonce, instance, contents))
}

fn change(
    s: &RuntimeObservation,
    candidate: Pending<'_>,
    nonce: String,
    instance: String,
    contents: String,
) -> Change {
    Change {
        site: s.source.site,
        expected_head: candidate.head.into(),
        expected_previous_revision: s.applied.as_ref().map(|r| r.revision),
        expected_runtime_container: instance,
        revision: candidate.revision,
        actor: candidate.actor.into(),
        nonce,
        limits: candidate.limits.clone(),
        contents,
    }
}

struct Pending<'a> {
    revision: i32,
    actor: &'a str,
    head: &'a str,
    limits: &'a Limits,
}
fn pending(request: &Request) -> Result<Pending<'_>, ApiError> {
    match request {
        Request::Submit {
            actor,
            expected_head,
            revision,
            limits,
        } => Ok(Pending {
            actor,
            head: expected_head,
            revision: *revision,
            limits,
        }),
        Request::State => Err(ApiError::validation("unexpected operation")),
    }
}

fn validate_change(
    s: &RuntimeObservation,
    revision: i32,
    actor: &str,
    head: &str,
) -> Result<(), ApiError> {
    if revision <= 0 || actor.is_empty() || actor.len() > 4096 || !valid_git_oid(head) {
        return Err(ApiError::validation("invalid resource apply request"));
    }
    if head != s.head || s.applied.as_ref().is_some_and(|r| revision <= r.revision) {
        return Err(ApiError::conflict(
            "resource controller state changed; reload",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;
