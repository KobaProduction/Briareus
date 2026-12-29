//! Durable owner-local jobs with cross-process Valkey wakeups.
mod db;
mod http;
mod idle;
mod lease;
pub use idle::Activity;
mod model;
mod signal;
mod store;
#[cfg(test)]
mod tests;
mod worker;
pub use http::{protected_routes, router, router_with_owner_routes};
pub use model::{Action, Job, Outcome, Plan, Run, now};
pub use store::{PreparedReset, Queue};
pub use worker::{Reporter, Worker};

pub fn maintenance_guard(_: &Job, action: &Action) -> bool {
    match action {
        Action::Edit {
            plan: Plan::Interval { seconds },
        } => *seconds >= 1,
        Action::Edit {
            plan: Plan::Cron { .. },
        } => true,
        Action::Edit { .. } => false,
        _ => true,
    }
}

pub fn idle_guard(_: &Job, action: &Action) -> bool {
    matches!(
        action,
        Action::Run
            | Action::Cancel
            | Action::Edit {
                plan: Plan::Idle { .. }
            }
    )
}
