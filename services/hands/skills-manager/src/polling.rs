//! Independent reconciliation of active GitHub libraries, including failure
//! visibility and durable stale-source detection across process restarts.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::sync_telemetry::{PollingHealth, SyncTelemetry};
use briareus_skills_registry::{SkillStore, SourceKind};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX))
}

async fn observe_health(store: &SkillStore, source: &str, active: bool, telemetry: &SyncTelemetry) {
    match store.polling_info(source).await {
        Ok(info) => telemetry.polling_health(PollingHealth {
            source,
            active,
            interval_minutes: info.interval_minutes,
            last_checked: info.last_checked_at,
            last_success: info.last_success_at,
        }),
        Err(_) => telemetry.worker_error("poll", "source_health"),
    }
}

enum ClaimResult {
    Claimed,
    NotDue,
    Failed,
}

async fn claim_due(
    store: &SkillStore,
    source: &str,
    checked_at: i64,
    telemetry: &SyncTelemetry,
) -> ClaimResult {
    match store.claim_poll(source, checked_at).await {
        Ok(true) => ClaimResult::Claimed,
        Ok(false) => ClaimResult::NotDue,
        Err(_) => {
            telemetry.worker_error("poll", "schedule_claim");
            ClaimResult::Failed
        }
    }
}

async fn sync_status(
    store: &SkillStore,
    source: &str,
    generation: u64,
    previous_active: Option<&str>,
) -> &'static str {
    match store.sync_github_polling(source, generation).await {
        Ok(next) if next.active.as_deref() != previous_active => "updated",
        Ok(_) => "unchanged",
        Err(_) => "failed",
    }
}

async fn finalize_poll(
    store: &SkillStore,
    source: &str,
    checked_at: i64,
    status: &'static str,
    telemetry: &SyncTelemetry,
) {
    if store.finish_poll(source, checked_at, status).await.is_err() {
        telemetry.worker_error("poll", "schedule_finalize");
    }
    observe_health(store, source, true, telemetry).await;
}

async fn inspect_active_source(
    store: &SkillStore,
    source: &briareus_skills_registry::SourceInfo,
    telemetry: &SyncTelemetry,
) {
    let id = &source.source.id;
    let checked_at = now();
    match claim_due(store, id, checked_at, telemetry).await {
        ClaimResult::Claimed => {}
        ClaimResult::NotDue => {
            observe_health(store, id, true, telemetry).await;
            return;
        }
        ClaimResult::Failed => return,
    }
    let status = sync_status(store, id, source.generation, source.active.as_deref()).await;
    finalize_poll(store, id, checked_at, status, telemetry).await;
}

async fn inspect_source(
    store: &SkillStore,
    source: &briareus_skills_registry::SourceInfo,
    telemetry: &SyncTelemetry,
) {
    if source.source.kind != SourceKind::Github {
        return;
    }
    if !source.settings.enabled || source.active.is_none() {
        observe_health(store, &source.source.id, false, telemetry).await;
        return;
    }
    inspect_active_source(store, source, telemetry).await;
}

async fn inspect(store: &SkillStore, telemetry: &SyncTelemetry) {
    let Ok(sources) = store.sources().await else {
        telemetry.worker_error("poll", "source_inventory");
        return;
    };
    for source in &sources {
        inspect_source(store, source, telemetry).await;
    }
}

pub(crate) async fn worker(store: SkillStore, telemetry: SyncTelemetry) {
    loop {
        telemetry.worker_tick("poll");
        inspect(&store, &telemetry).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}
