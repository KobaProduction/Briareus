//! Independent reconciliation worker: a missed GitHub webhook cannot leave an
//! enabled library stale forever. No Control Panel process or OAuth is needed.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use briareus_skills_registry::{SkillStore, SourceKind};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX))
}

async fn inspect(store: &SkillStore) {
    let Ok(sources) = store.sources().await else {
        return;
    };
    for source in sources {
        if source.source.kind != SourceKind::Github
            || !source.settings.enabled
            || source.active.is_none()
        {
            continue;
        }
        let checked_at = now();
        if !matches!(
            store.claim_poll(&source.source.id, checked_at).await,
            Ok(true)
        ) {
            continue;
        }
        let status = match store
            .sync_github_polling(&source.source.id, source.generation)
            .await
        {
            Ok(next) if next.active != source.active => "updated",
            Ok(_) => "unchanged",
            Err(_) => "failed",
        };
        // A failed finish remains fenced by the short lease and is retried.
        let _ = store
            .finish_poll(&source.source.id, checked_at, status)
            .await;
    }
}

pub(crate) async fn worker(store: SkillStore) {
    loop {
        inspect(&store).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}
