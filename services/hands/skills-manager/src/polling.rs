//! Independent reconciliation of active GitHub libraries, including failure
//! visibility and durable stale-source detection across process restarts.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::sync_telemetry::SyncTelemetry;
use briareus_skills_registry::{SkillStore, SourceKind};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX))
}

async fn observe_health(store: &SkillStore, source: &str, active: bool, telemetry: &SyncTelemetry) {
    match store.polling_info(source).await {
        Ok(info) => telemetry.polling_health(
            source,
            active,
            info.interval_minutes,
            info.last_checked_at,
            info.last_success_at,
        ),
        Err(_) => telemetry.worker_error("poll", "source_health"),
    }
}

async fn inspect(store: &SkillStore, telemetry: &SyncTelemetry) {
    let sources = match store.sources().await {
        Ok(sources) => sources,
        Err(_) => {
            telemetry.worker_error("poll", "source_inventory");
            return;
        }
    };
    for source in sources {
        if source.source.kind != SourceKind::Github {
            continue;
        }
        let id = &source.source.id;
        if !source.settings.enabled || source.active.is_none() {
            observe_health(store, id, false, telemetry).await;
            continue;
        }
        let checked_at = now();
        match store.claim_poll(id, checked_at).await {
            Ok(true) => {}
            Ok(false) => {
                observe_health(store, id, true, telemetry).await;
                continue;
            }
            Err(_) => {
                telemetry.worker_error("poll", "schedule_claim");
                continue;
            }
        }
        let status = match store.sync_github_polling(id, source.generation).await {
            Ok(next) if next.active != source.active => "updated",
            Ok(_) => "unchanged",
            Err(_) => "failed",
        };
        if store.finish_poll(id, checked_at, status).await.is_err() {
            telemetry.worker_error("poll", "schedule_finalize");
        }
        observe_health(store, id, true, telemetry).await;
    }
}

pub(crate) async fn worker(store: SkillStore, telemetry: SyncTelemetry) {
    loop {
        telemetry.worker_tick("poll");
        inspect(&store, &telemetry).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}
