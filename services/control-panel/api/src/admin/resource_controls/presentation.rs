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
    let observed = runtime.map_or_else(|| json!(observed), numeric_projection);
    let modes = runtime.map(mode_projection);
    json!({"node":scope.node,"target":scope.target.key(),"saved":saved,"observed":observed,"declared_modes":modes,
        "apply_available":ready,"source_revision":head,"stage":phase,"shm_change":"recreate"})
}

fn numeric_projection(r: &super::CurrentLimits) -> Value {
    json!({"cpu_millicores":r.cpu_millicores,"memory_mib":r.memory_mib,
        "pids_limit":r.pids_limit.finite(),"shm_mib":r.shm_mib})
}
fn mode_projection(r: &super::CurrentLimits) -> Value {
    let cpu = r.cpu_millicores.is_none().then_some("unlimited");
    let pids = match r.pids_limit {
        super::PidsSetting::Count(_) => None,
        super::PidsSetting::Default(super::PidsDefault::Inherited) => Some("inherited"),
        super::PidsSetting::Default(_) => Some("unlimited"),
    };
    json!({"cpu_millicores":cpu,"pids_limit":pids})
}
