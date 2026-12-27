//! Node-wide administration projections. Gateway and Hands remain authoritative;
//! these workers are optional readers and never participate in MCP execution.
use crate::{
    admin::AdminState,
    admin_hands,
    snapshots::{self, CoverageParameters, OVERVIEW, WORKSPACE},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::task::JoinHandle;

// The existing snapshot freshness budget is shared with initial database rows.
pub(crate) const GHIDRA_OVERVIEW_FRESHNESS_SECONDS: i32 = 30;
pub(crate) const WORKSPACE_STATISTICS_FRESHNESS_SECONDS: i32 = 300;

/// Start independent owner readers and event relays for the optional Panel API.
pub(crate) fn spawn(state: &AdminState) -> Vec<JoinHandle<()>> {
    vec![
        tokio::spawn(state.core.events.clone().listen()),
        tokio::spawn(state.core.events.clone().listen_playwright()),
        tokio::spawn(state.telemetry.clone().run()),
        tokio::spawn(crate::appium_admin::run_health_projection(state.clone())),
        tokio::spawn(publish_workspace_and_browser_status(state.clone())),
        tokio::spawn(reconcile_gateway_tool_calls(state.clone())),
        tokio::spawn(refresh_ghidra_overview(state.clone())),
        tokio::spawn(refresh_workspace_statistics(state.clone())),
        tokio::spawn(refresh_ghidra_coverage(state.clone())),
    ]
}

async fn publish_workspace_snapshot(state: &AdminState) {
    if let Ok((workspace, workspace_meta)) = state.snapshots.view(WORKSPACE).await {
        state
            .publish(
                "system.metrics",
                "snapshot",
                json!({"workspace":workspace,"workspace_meta":workspace_meta}),
            )
            .await;
    }
}

async fn publish_browser_runtime(state: &AdminState) {
    let value = admin_hands::browser_value(state)
        .await
        .unwrap_or_else(|_| json!({"available":false,"reason":"service_unavailable"}));
    state.publish("browser.runtime", "state", value).await;
}

async fn publish_workspace_and_browser_status(state: AdminState) {
    loop {
        publish_workspace_snapshot(&state).await;
        publish_browser_runtime(&state).await;
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

#[derive(Debug, PartialEq)]
enum GatewayCallPublication {
    Snapshot(Value),
    Unavailable,
}

/// One coalesced Gateway audit feed per API node, not one read per browser tab.
#[derive(Default)]
struct GatewayCallFeed {
    previous: Option<Value>,
    unavailable: bool,
}

impl GatewayCallFeed {
    fn observed(&mut self, snapshot: Value) -> Option<GatewayCallPublication> {
        let changed = self.previous.as_ref() != Some(&snapshot) || self.unavailable;
        self.previous = Some(snapshot.clone());
        self.unavailable = false;
        changed.then_some(GatewayCallPublication::Snapshot(snapshot))
    }

    fn unavailable(&mut self) -> Option<GatewayCallPublication> {
        if self.unavailable {
            return None;
        }
        self.unavailable = true;
        Some(GatewayCallPublication::Unavailable)
    }
}

async fn publish_gateway_call(state: &AdminState, event: GatewayCallPublication) {
    match event {
        GatewayCallPublication::Snapshot(snapshot) => {
            state.publish("gateway.calls", "snapshot", snapshot).await;
        }
        GatewayCallPublication::Unavailable => {
            state
                .publish(
                    "gateway.calls",
                    "unavailable",
                    json!({"code":"gateway_audit_unavailable"}),
                )
                .await;
        }
    }
}

async fn read_gateway_calls(state: &AdminState, feed: &mut GatewayCallFeed) {
    let event = match state.identity.audit_recent(None, 100).await {
        Ok(snapshot) => feed.observed(snapshot),
        Err(_) => feed.unavailable(),
    };
    if let Some(event) = event {
        publish_gateway_call(state, event).await;
    } else if !feed.unavailable {
        // Keep a verified unchanged snapshot available to late subscribers.
        state.core.events.refresh_gateway_snapshot().await;
    }
}

#[cfg(feature = "local-ui-dev")]
pub(crate) fn spawn_local_ui_diagnostics(state: AdminState) {
    tokio::spawn(reconcile_gateway_tool_calls(state.clone()));
    tokio::spawn(async move {
        loop {
            publish_workspace_snapshot(&state).await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });
}

async fn reconcile_gateway_tool_calls(state: AdminState) {
    let mut cadence = tokio::time::interval(Duration::from_secs(5));
    cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut feed = GatewayCallFeed::default();
    loop {
        cadence.tick().await;
        read_gateway_calls(&state, &mut feed).await;
    }
}

/// Every snapshot refresh first acquires its owner-owned freshness lease.
async fn claim_due_snapshot(state: &AdminState, key: &str, threshold_seconds: i64) -> bool {
    state
        .snapshots
        .claim(key, threshold_seconds)
        .await
        .is_ok_and(|claimed| claimed)
}

async fn save_overview(state: &AdminState, value: Value) {
    let revision = value.get("queue_revision").cloned();
    let previous = state
        .snapshots
        .view(OVERVIEW)
        .await
        .ok()
        .and_then(|(v, _)| v.get("queue_revision").cloned());
    if state.snapshots.success(OVERVIEW, value).await.is_ok()
        && revision.is_some()
        && revision != previous
    {
        state
            .publish("management.events", "analysis.jobs.changed", json!({}))
            .await;
    }
}
async fn update_ghidra_overview_snapshot(state: &AdminState) {
    match snapshots::overview(&state.hands).await {
        Ok(value) => save_overview(state, value).await,
        Err(_) => {
            let _ = state.snapshots.error(OVERVIEW).await;
        }
    }
}

async fn refresh_ghidra_overview_once(state: &AdminState) {
    if !state.hands.connected("ghidra").await {
        return;
    }
    if !claim_due_snapshot(
        state,
        OVERVIEW,
        i64::from(GHIDRA_OVERVIEW_FRESHNESS_SECONDS) - 10,
    )
    .await
    {
        return;
    }
    update_ghidra_overview_snapshot(state).await;
}

async fn refresh_ghidra_overview(state: AdminState) {
    loop {
        refresh_ghidra_overview_once(&state).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn workspace_statistics_due(state: &AdminState) -> bool {
    state.hands.connected("server").await
        && claim_due_snapshot(
            state,
            WORKSPACE,
            i64::from(WORKSPACE_STATISTICS_FRESHNESS_SECONDS) - 30,
        )
        .await
}

async fn refresh_workspace_once(state: &AdminState) {
    if !workspace_statistics_due(state).await {
        return;
    }
    let files = state.files.clone();
    match tokio::task::spawn_blocking(move || files.stats()).await {
        Ok(Ok(value)) => {
            let _ = state.snapshots.success(WORKSPACE, value).await;
        }
        _ => {
            let _ = state.snapshots.error(WORKSPACE).await;
        }
    }
}

async fn refresh_workspace_statistics(state: AdminState) {
    loop {
        refresh_workspace_once(&state).await;
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

async fn refresh_coverage_row(
    state: &AdminState,
    key: &str,
    parameters: &CoverageParameters,
    seconds: i32,
) {
    if !claim_due_snapshot(state, key, i64::from(seconds)).await {
        return;
    }
    match snapshots::coverage(&state.hands, parameters).await {
        Ok(value) => {
            let _ = state.snapshots.success(key, value).await;
        }
        Err(_) => {
            let _ = state.snapshots.error(key).await;
        }
    }
}

async fn refresh_ghidra_coverage_once(state: &AdminState) {
    if !state.hands.connected("ghidra").await {
        return;
    }
    if let Ok(due) = state.snapshots.coverage_due().await {
        for (key, parameters, seconds) in due {
            refresh_coverage_row(state, &key, &parameters, seconds).await;
        }
    }
}

async fn refresh_ghidra_coverage(state: AdminState) {
    loop {
        refresh_ghidra_coverage_once(&state).await;
        let _ = tokio::time::timeout(Duration::from_secs(60), state.coverage_wake.notified()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_gateway_tool_calls_are_not_published_twice() {
        let mut feed = GatewayCallFeed::default();
        let first = json!({"calls":[{"id":"one"}]});
        assert_eq!(
            feed.observed(first.clone()),
            Some(GatewayCallPublication::Snapshot(first.clone()))
        );
        assert_eq!(feed.observed(first), None);
        let next = json!({"calls":[{"id":"two"}]});
        assert_eq!(
            feed.observed(next.clone()),
            Some(GatewayCallPublication::Snapshot(next))
        );
    }

    #[test]
    fn gateway_outage_notifies_once_per_episode() {
        let mut feed = GatewayCallFeed::default();
        assert_eq!(
            feed.unavailable(),
            Some(GatewayCallPublication::Unavailable)
        );
        assert_eq!(feed.unavailable(), None);
        let recovered = json!({"calls":[]});
        assert_eq!(
            feed.observed(recovered.clone()),
            Some(GatewayCallPublication::Snapshot(recovered))
        );
        assert_eq!(
            feed.unavailable(),
            Some(GatewayCallPublication::Unavailable)
        );
    }

    #[test]
    fn gateway_recovery_republishes_unchanged_snapshot() {
        let mut feed = GatewayCallFeed::default();
        let snapshot = json!({"calls":[{"id":"same"}]});
        assert!(feed.observed(snapshot.clone()).is_some());
        assert_eq!(
            feed.unavailable(),
            Some(GatewayCallPublication::Unavailable)
        );
        assert_eq!(
            feed.observed(snapshot.clone()),
            Some(GatewayCallPublication::Snapshot(snapshot.clone()))
        );
        assert_eq!(feed.observed(snapshot), None);
    }
}
