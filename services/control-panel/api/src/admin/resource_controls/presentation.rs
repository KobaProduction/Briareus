use super::{
    adapter::ControlState,
    store::{Saved, Scope},
    targets::Observed,
};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    NoDraft,
    SavedNotApplied,
    PendingRollout,
    Verified,
    Drift,
}
fn stage(saved: Option<&Saved>, control: Option<&ControlState>) -> Stage {
    let Some(saved) = saved else {
        return Stage::NoDraft;
    };
    let Some(control) = control else {
        return Stage::SavedNotApplied;
    };
    let Some(receipt) = &control.receipt else {
        return Stage::SavedNotApplied;
    };
    if receipt.revision != saved.revision || receipt.limits != saved.limits {
        return Stage::SavedNotApplied;
    }
    verify_execution(saved, control, &receipt.commit)
}

fn verify_execution(saved: &Saved, control: &ControlState, commit: &str) -> Stage {
    let Some(observed) = &control.runtime else {
        return Stage::PendingRollout;
    };
    if observed.deploy_commit != commit || !observed.healthy || !observed.fresh() {
        return Stage::PendingRollout;
    }
    if observed.limits == saved.limits {
        Stage::Verified
    } else {
        Stage::Drift
    }
}

pub(super) fn view_value(
    scope: Scope<'_>,
    saved: Option<Saved>,
    observed: Option<Observed>,
    control: Option<ControlState>,
) -> Value {
    let phase = stage(saved.as_ref(), control.as_ref());
    let ready = control.as_ref().is_some_and(|view| view.eligible);
    let head = control.as_ref().filter(|_| ready).map(|view| &view.head);
    let runtime = control.as_ref().and_then(|view| {
        view.runtime
            .as_ref()
            .filter(|r| r.fresh())
            .map(|r| &r.limits)
    });
    let observed = runtime.map_or_else(|| json!(observed), |r| json!(r));
    json!({"node":scope.node,"target":scope.target.key(),"saved":saved,"observed":observed,
        "apply_available":ready,"source_revision":head,"stage":phase,"shm_change":"recreate"})
}
