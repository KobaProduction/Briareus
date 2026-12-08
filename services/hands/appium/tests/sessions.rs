use briareus_appium::{
    Error,
    profiles::{Operation, Profile, Profiles},
    sessions::{Client, Factory, Sessions},
};
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
struct State {
    calls: Mutex<Vec<(&'static str, Value)>>,
    transport_lost: AtomicBool,
    reject: AtomicBool,
    stopped: AtomicBool,
    pause: AtomicBool,
    dispatched: tokio::sync::Notify,
}
#[derive(Clone, Default)]
struct Fake(Arc<State>);
impl Factory for Fake {
    type Client = Self;
    async fn start(&self, _: &Profile) -> Result<Self, Error> {
        Ok(self.clone())
    }
}
impl Client for Fake {
    async fn call(&mut self, tool: &'static str, args: Value) -> Result<CallToolResult, Error> {
        self.0.calls.lock().unwrap().push((tool, args));
        if self.0.pause.load(Ordering::SeqCst) {
            self.0.dispatched.notify_one();
            std::future::pending::<()>().await;
        }
        if self.0.transport_lost.load(Ordering::SeqCst) {
            return Err(Error::Uncertain);
        }
        if self.0.reject.load(Ordering::SeqCst) {
            return Ok(CallToolResult::error(vec![ContentBlock::text("rejected")]));
        }
        Ok(CallToolResult::structured(json!({"ok":true})))
    }
    async fn stop(&mut self) -> Result<(), Error> {
        self.0.stopped.store(true, Ordering::SeqCst);
        Ok(())
    }
}
fn profiles() -> Profiles {
    Profiles::parse(r#"[
      {"id":"avd","platform":"android","server_url":"https://android.example.invalid:4723",
       "device_id":"emulator-5554","device_name":"Android fixture","app_id":"org.example.fixture","activity":".Main"},
      {"id":"sim","platform":"ios","server_url":"https://ios.example.invalid:4723",
       "device_id":"sim-1","device_name":"iOS fixture","app_id":"org.example.fixture"}
    ]"#).unwrap()
}
#[tokio::test]
async fn explicit_owners_and_profiles_cannot_cross_sessions() {
    let fake = Fake::default();
    let sessions = Sessions::new(profiles(), fake.clone());
    sessions.create("connection-a", "avd").await.unwrap();
    sessions.create("connection-b", "sim").await.unwrap();
    assert_eq!(
        sessions.create("connection-b", "avd").await,
        Err(Error::Busy)
    );
    assert_eq!(
        sessions
            .operate("connection-b", "avd", &Operation::Hierarchy {})
            .await
            .unwrap_err(),
        Error::NotOwned
    );
    assert_eq!(
        sessions.close("connection-a", "sim").await,
        Err(Error::NotOwned)
    );
    assert_eq!(fake.0.calls.lock().unwrap().len(), 2);
    sessions
        .operate("connection-a", "avd", &Operation::Hierarchy {})
        .await
        .unwrap();
    sessions
        .operate(
            "connection-b",
            "sim",
            &Operation::Tap {
                element_id: "fixture".into(),
            },
        )
        .await
        .unwrap();
    sessions.close("connection-a", "avd").await.unwrap();
    sessions.close("connection-b", "sim").await.unwrap();
    assert!(fake.0.stopped.load(Ordering::SeqCst));
    sessions.create("connection-b", "avd").await.unwrap();
    let calls = fake.0.calls.lock().unwrap();
    assert_eq!(calls[0].1["capabilities"]["platformName"], "Android");
    assert_eq!(calls[1].1["capabilities"]["platformName"], "iOS");
    assert_eq!(calls[2].0, "appium_get_page_source");
    assert_eq!(calls[3].0, "appium_gesture");
    assert_eq!(calls[4].1, json!({"action":"delete"}));
    assert_eq!(calls[5].1, json!({"action":"delete"}));
}
#[tokio::test]
async fn ambiguous_transport_failure_never_replays_or_frees_profile() {
    let fake = Fake::default();
    let sessions = Sessions::new(profiles(), fake.clone());
    sessions.create("connection-a", "avd").await.unwrap();
    fake.0.transport_lost.store(true, Ordering::SeqCst);
    assert_eq!(
        sessions
            .operate("connection-a", "avd", &Operation::Back {})
            .await
            .unwrap_err(),
        Error::Uncertain
    );
    assert_eq!(
        sessions.create("connection-a", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(
        sessions.close("connection-a", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(fake.0.calls.lock().unwrap().len(), 2);
    fake.0.transport_lost.store(false, Ordering::SeqCst);
    sessions.create("connection-b", "sim").await.unwrap();
    sessions.close("connection-b", "sim").await.unwrap();
}
#[tokio::test]
async fn confirmed_rejection_preserves_owner_but_failed_delete_is_not_success() {
    let fake = Fake::default();
    let sessions = Sessions::new(profiles(), fake.clone());
    sessions.create("connection-a", "avd").await.unwrap();
    fake.0.reject.store(true, Ordering::SeqCst);
    assert_eq!(
        sessions
            .operate("connection-a", "avd", &Operation::Hierarchy {})
            .await
            .unwrap_err(),
        Error::Rejected
    );
    fake.0.reject.store(false, Ordering::SeqCst);
    sessions
        .operate("connection-a", "avd", &Operation::Screenshot {})
        .await
        .unwrap();
    fake.0.reject.store(true, Ordering::SeqCst);
    assert_eq!(
        sessions.close("connection-a", "avd").await,
        Err(Error::Uncertain)
    );
    assert!(!fake.0.stopped.load(Ordering::SeqCst));
    assert_eq!(
        sessions.create("connection-b", "avd").await,
        Err(Error::Uncertain)
    );
}

#[tokio::test]
async fn cancelled_dispatched_call_does_not_release_or_replay_device() {
    let fake = Fake::default();
    let sessions = Arc::new(Sessions::new(profiles(), fake.clone()));
    sessions.create("connection-a", "avd").await.unwrap();
    fake.0.pause.store(true, Ordering::SeqCst);
    let cloned = sessions.clone();
    let job = tokio::spawn(async move {
        cloned
            .operate("connection-a", "avd", &Operation::Back {})
            .await
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        fake.0.dispatched.notified(),
    )
    .await
    .unwrap();
    assert_eq!(
        sessions.create("connection-b", "avd").await,
        Err(Error::Busy)
    );
    job.abort();
    assert!(job.await.unwrap_err().is_cancelled());
    assert_eq!(
        sessions.create("connection-b", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(
        sessions.close("connection-a", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(fake.0.calls.lock().unwrap().len(), 2);
    fake.0.pause.store(false, Ordering::SeqCst);
    sessions.create("connection-b", "sim").await.unwrap();
    sessions.close("connection-b", "sim").await.unwrap();
}

#[tokio::test]
async fn durable_reservation_survives_crash_and_blocks_overlapping_hand() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("appium-reservations.json");
    let fake = Fake::default();
    let first = Sessions::with_state_file(profiles(), fake.clone(), path.clone()).unwrap();
    first.create("first-lease", "avd").await.unwrap();
    let snapshot = std::fs::read_to_string(&path).unwrap();
    assert!(snapshot.contains("\"avd\""));
    assert!(!snapshot.contains("first-lease"));
    assert!(!snapshot.contains("https://"));
    // A second Hand cannot allocate the same physical device while the
    // original container still owns its filesystem lock.
    assert!(matches!(
        Sessions::with_state_file(profiles(), fake.clone(), path.clone()),
        Err(Error::Busy)
    ));
    drop(first);
    // After an unclean stop the external session may still exist.
    let restarted = Sessions::with_state_file(profiles(), fake.clone(), path.clone()).unwrap();
    assert_eq!(
        restarted.create("other-lease", "avd").await,
        Err(Error::Uncertain)
    );
    // Independent profiles remain usable.
    restarted.create("second-lease", "sim").await.unwrap();
    restarted.close("second-lease", "sim").await.unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains("\"avd\""));
    drop(restarted);
    // Only an operator, after *independent remote verification* of session
    // deletion, may clear the stale reservation while the Hand is stopped.
    std::fs::write(&path, r#"{"version":1,"reserved":[]}"#).unwrap();
    let reconciled = Sessions::with_state_file(profiles(), fake, path).unwrap();
    reconciled.create("new-lease", "avd").await.unwrap();
    reconciled.close("new-lease", "avd").await.unwrap();
}

#[test]
fn corrupted_or_unknown_durable_reservations_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("reservations.json");
    std::fs::write(&file, b"{bad-json").unwrap();
    assert!(matches!(
        Sessions::with_state_file(profiles(), Fake::default(), file.clone()),
        Err(Error::Configuration)
    ));
    std::fs::write(&file, r#"{"version":1,"reserved":["missing-profile"]}"#).unwrap();
    assert!(matches!(
        Sessions::with_state_file(profiles(), Fake::default(), file),
        Err(Error::Configuration)
    ));
}
