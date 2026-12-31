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
        tokio::spawn(state.core.events.clone().listen_scheduler()),
        tokio::spawn(state.core.events.clone().listen_statistics()),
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

fn scheduler_owners(snapshot: &[crate::dependencies::Availability]) -> [bool; 3] {
    ["playwright", "ghidra", "serena"].map(|owner| {
        snapshot
            .iter()
            .any(|a| a.connected && a.identity.id == owner)
    })
}

async fn publish_workspace_and_browser_status(state: AdminState) {
    let mut previous = None;
    loop {
        // A startup event may precede expiry of the node-wide negative cache.
        let current = scheduler_owners(&state.directory.snapshot().await);
        if previous.replace(current) != Some(current) {
            state
                .publish("scheduler.jobs", "reconcile", json!({}))
                .await;
        }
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
    let cursor = feed
        .previous
        .as_ref()
        .and_then(|v| v["journal_bytes"].as_u64());
    let result = match cursor {
        Some(after) if !feed.unavailable => state.identity.audit_updates(after).await,
        _ => state.identity.audit_recent(None, 100).await,
    };
    let event = match result {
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
    if std::env::var_os("BRIAREUS_LOCAL_GHIDRA_PORT").is_some() {
        tokio::spawn(refresh_ghidra_overview(state.clone()));
        tokio::spawn(refresh_ghidra_coverage(state.clone()));
    }
    tokio::spawn(reconcile_gateway_tool_calls(state.clone()));
    tokio::spawn(async move {
        loop {
            publish_workspace_snapshot(&state).await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });
}

async fn reconcile_gateway_tool_calls(state: AdminState) {
    let mut feed = GatewayCallFeed::default();
    loop {
        read_gateway_calls(&state, &mut feed).await;
        // Bound fanout under bursts and back off while an older Gateway rejects long reads.
        let delay = if feed.unavailable { 2500 } else { 200 };
        tokio::time::sleep(Duration::from_millis(delay)).await;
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

pub(crate) static OVERVIEW_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

fn changed_rows(old: &Value, new: &Value) -> bool {
    ["projects", "workers"]
        .iter()
        .any(|key| old[key] != new[key])
}

async fn notify_overview(state: &AdminState) {
    state
        .publish("management.events", "analysis.overview.changed", json!({}))
        .await;
}

async fn save_overview(state: &AdminState, value: Value) -> bool {
    let (old, meta) = state.snapshots.view(OVERVIEW).await.unwrap_or_default();
    let rows = changed_rows(&old, &value)
        || meta["stale"] == true
        || meta["error_type"].as_str().is_some_and(|s| !s.is_empty());
    let jobs =
        value.get("queue_revision").is_some() && value["queue_revision"] != old["queue_revision"];
    if state.snapshots.success(OVERVIEW, value).await.is_err() {
        return false;
    }
    if rows {
        notify_overview(state).await;
    }
    if jobs {
        state
            .publish("management.events", "analysis.jobs.changed", json!({}))
            .await;
    }
    true
}

async fn update_ghidra_overview_snapshot(state: &AdminState) {
    if let Ok(value) = snapshots::overview(&state.hands).await
        && save_overview(state, value).await
    {
        return;
    }
    let _ = state.snapshots.error(OVERVIEW).await;
    notify_overview(state).await;
}

async fn refresh_ghidra_overview_once(state: &AdminState) {
    if !state.hands.connected("ghidra").await {
        if let Ok((_, meta)) = state.snapshots.view(OVERVIEW).await
            && meta["status"] == "ready"
            && meta["stale"] == true
            && state.snapshots.error(OVERVIEW).await.is_ok()
        {
            notify_overview(state).await;
        }
        return;
    }
    let interval = i64::from(GHIDRA_OVERVIEW_FRESHNESS_SECONDS) - 10;
    if claim_due_snapshot(state, OVERVIEW, interval).await {
        update_ghidra_overview_snapshot(state).await;
    }
}

async fn refresh_ghidra_overview(state: AdminState) {
    loop {
        refresh_ghidra_overview_once(&state).await;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(5)) => {},
            _ = OVERVIEW_CHANGED.notified() => {
                // One reader processes both periodic reconciliation and coalesced writes.
                if claim_due_snapshot(&state, OVERVIEW, 0).await {
                    update_ghidra_overview_snapshot(&state).await;
                }
            }
        }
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
    fn overview_invalidates_only_for_project_and_worker_changes() {
        let previous = json!({"projects":[{"session":"active"}],"workers":[{"state":"idle"}],"queue_revision":1});
        let mut next = previous.clone();
        next["queue_revision"] = json!(2);
        assert!(!changed_rows(&previous, &next));
        next["workers"][0]["state"] = json!("busy");
        assert!(changed_rows(&previous, &next));
        next["workers"] = previous["workers"].clone();
        next["projects"][0]["session"] = json!("available");
        assert!(changed_rows(&previous, &next));
    }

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
