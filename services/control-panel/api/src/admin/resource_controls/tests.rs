use super::{
    adapter::{self, ApplyIntent},
    model::{Limits, Update},
    store::{Scope, Store},
    targets::Target,
};
mod pg;
use crate::database::{Database, DatabaseSettings};

fn limits() -> Limits {
    Limits {
        cpu_millicores: 2500,
        memory_mib: 1536,
        pids_limit: 512,
        shm_mib: 256,
    }
}
fn edit(expected_revision: i32) -> Update {
    Update {
        expected_revision,
        limits: limits(),
    }
}
fn scope(node: &str) -> Scope<'_> {
    Scope {
        node,
        target: Target::ProviderChromium,
    }
}

#[test]
fn empty_values_impossible_and_large_shm_rejected() {
    let mut m = limits();
    m.shm_mib = m.memory_mib + 1;
    assert!(m.validate().is_err());
    m.shm_mib = 0;
    assert!(m.validate().is_err());
    assert!(edit(-1).next_revision().is_err());
    assert!(edit(i32::MAX).next_revision().is_err());
}

#[test]
fn payload_cannot_select_other_node_or_add_commands() {
    let mut body = serde_json::json!({"expected_revision":0,"limits":limits()});
    body["node"] = "other".into();
    assert!(serde_json::from_value::<Update>(body.clone()).is_err());
    body.as_object_mut().unwrap().remove("node");
    body["limits"]["image"] = "other".into();
    assert!(serde_json::from_value::<Update>(body).is_err());
}

#[tokio::test]
async fn unconfigured_adapter_cannot_claim_success() {
    let m = limits();
    let intent = ApplyIntent {
        node: "A",
        target: Target::ProviderChromium,
        revision: 1,
        actor: "admin",
        expected_head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        limits: &m,
    };
    let Err(err) = adapter::submit(None, intent).await else {
        panic!("unexpected apply receipt")
    };
    assert_eq!(err.0, axum::http::StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn stale_save_is_rejected_and_separate_nodes_stay_separate() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    let store = Store::open(&db).await.unwrap();
    let here = scope("A");
    assert_eq!(store.save(&here, "actor", &edit(0)).await.unwrap(), 1);
    assert!(store.get(&scope("B")).await.unwrap().is_none());
    let first = edit(1);
    let next = edit(1);
    let (a, b) = tokio::join!(
        store.save(&here, "A", &first),
        store.save(&here, "B", &next)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let stored = store.get(&here).await.unwrap().unwrap();
    assert_eq!((stored.revision, stored.limits), (2, limits()));
}

#[tokio::test]
async fn persisted_limits_survive_store_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("panel.sqlite");
    let db = Database::connect(DatabaseSettings::Sqlite(path))
        .await
        .unwrap();
    let store = Store::open(&db).await.unwrap();
    let here = scope("A");
    store.save(&here, "admin", &edit(0)).await.unwrap();
    drop(store);
    let reopened = Store::open(&db).await.unwrap();
    assert_eq!(reopened.get(&here).await.unwrap().unwrap().limits, limits());
}
