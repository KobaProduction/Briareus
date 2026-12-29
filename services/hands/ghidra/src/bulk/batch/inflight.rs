//! Serialize only duplicate requests while the first caller still runs.
//! Durable idempotency is enforced by native program receipts.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
};
use tokio::sync::Mutex as AsyncMutex;

type Identity = (String, String, String);
type Pending = HashMap<Identity, Weak<AsyncMutex<()>>>;
static REQUESTS: LazyLock<Mutex<Pending>> = LazyLock::new(Mutex::default);

pub(super) fn lock(project: &str, file: &str, id: &str) -> Arc<AsyncMutex<()>> {
    let key = (project.to_owned(), file.to_owned(), id.to_owned());
    let mut pending = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    pending.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = pending.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(AsyncMutex::new(()));
    pending.insert(key, Arc::downgrade(&lock));
    lock
}

#[tokio::test]
async fn duplicate_waits_without_holding_unrelated_calls() {
    let first = lock("project", "file", "uuid");
    let held = first.lock().await;
    let retry = lock("project", "file", "uuid");
    assert!(retry.try_lock().is_err());
    assert!(lock("project", "other", "uuid").try_lock().is_ok());
    assert!(lock("project", "file", "new").try_lock().is_ok());
    drop(held);
    assert!(retry.try_lock().is_ok());
}
