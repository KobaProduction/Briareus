//! Bounded, transport-neutral update observations. The owner Hand decides how
//! they are exported. No audit history or credentials are stored in the registry.
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncTrigger {
    Import,
    Manual,
    Webhook,
    Poll,
}
impl SyncTrigger {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Manual => "manual",
            Self::Webhook => "webhook",
            Self::Poll => "poll",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPhase {
    Admission,
    Configuration,
    FetchHead,
    FetchArchive,
    Persist,
}
impl SyncPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admission => "admission",
            Self::Configuration => "configuration",
            Self::FetchHead => "fetch_head",
            Self::FetchArchive => "fetch_archive",
            Self::Persist => "persist",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncResult {
    Updated,
    Unchanged,
    Failed,
}
impl SyncResult {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SyncObservation<'a> {
    pub source: &'a str,
    pub trigger: SyncTrigger,
    pub result: SyncResult,
    pub phase: SyncPhase,
    pub error_category: &'static str,
    pub elapsed: Duration,
}

pub trait SyncObserver: Send + Sync {
    fn observe(&self, event: SyncObservation<'_>);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SkillError, SkillStore, SourceKind, SourceSpec,
        database::{Database, DatabaseSettings},
    };
    use std::sync::{Arc, Mutex};

    type ObservationRow = (String, SyncTrigger, SyncResult, SyncPhase, &'static str);
    #[derive(Default)]
    struct Capture(Mutex<Vec<ObservationRow>>);
    impl SyncObserver for Capture {
        fn observe(&self, event: SyncObservation<'_>) {
            self.0.lock().unwrap().push((
                event.source.to_owned(),
                event.trigger,
                event.result,
                event.phase,
                event.error_category,
            ));
        }
    }

    async fn observed_store(capture: Arc<Capture>) -> (Database, SkillStore) {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        let store = SkillStore::new(db.clone()).with_sync_observer(capture);
        store
            .create(SourceSpec {
                id: "fixture".into(),
                kind: SourceKind::Github,
                repository: "Example/Workflow".into(),
                marketplace_root: String::new(),
            })
            .await
            .unwrap();
        (db, store)
    }

    async fn assert_admission_failures(store: &SkillStore) {
        assert_eq!(
            store.sync_github("fixture", 0).await,
            Err(SkillError::Disabled)
        );
        assert_eq!(
            store.sync_github_polling("fixture", 0).await,
            Err(SkillError::Disabled)
        );
        assert_eq!(
            store.sync_github_branch("fixture", 0, "invalid..ref").await,
            Err(SkillError::Disabled)
        );
        assert_eq!(
            store.import_github("absent", 0).await,
            Err(SkillError::NotFound)
        );
    }

    fn assert_manual_poll_events(events: &[ObservationRow]) {
        assert_eq!(
            events[0],
            (
                "fixture".into(),
                SyncTrigger::Manual,
                SyncResult::Failed,
                SyncPhase::Admission,
                "disabled"
            )
        );
        assert_eq!(events[1].1, SyncTrigger::Poll);
        assert_eq!(events[2].1, SyncTrigger::Webhook);
    }

    fn assert_import_event(event: &ObservationRow) {
        assert_eq!(
            *event,
            (
                "absent".into(),
                SyncTrigger::Import,
                SyncResult::Failed,
                SyncPhase::Admission,
                "not_found"
            )
        );
    }

    fn assert_observations(capture: &Capture) {
        let events = capture.0.lock().unwrap().clone();
        assert_eq!(events.len(), 4);
        assert_manual_poll_events(&events);
        assert_import_event(&events[3]);
    }

    #[tokio::test]
    async fn manual_webhook_poll_and_import_failures_are_independently_attributed() {
        let capture = Arc::new(Capture::default());
        let (db, store) = observed_store(capture.clone()).await;
        assert_admission_failures(&store).await;
        assert_observations(&capture);
        db.close().await;
    }
}
