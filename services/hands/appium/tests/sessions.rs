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

#[derive(Debug, PartialEq, Eq)]
enum FakeCall {
    Create,
    Operate(Operation),
    Delete,
}

#[derive(Default)]
struct State {
    calls: Mutex<Vec<FakeCall>>,
    started_capabilities: Mutex<Vec<Value>>,
    transport_lost: AtomicBool,
    reject: AtomicBool,
    stopped: AtomicBool,
    pause: AtomicBool,
    dispatched: tokio::sync::Notify,
}
#[derive(Clone, Default)]
struct Fake(Arc<State>);

impl Fake {
    async fn respond(&mut self, call: FakeCall) -> Result<CallToolResult, Error> {
        self.0.calls.lock().unwrap().push(call);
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
}

impl Factory for Fake {
    type Client = Self;

    async fn start(&self, profile: &Profile) -> Result<Self, Error> {
        self.0
            .started_capabilities
            .lock()
            .unwrap()
            .push(profile.capabilities());
        Ok(self.clone())
    }
}

impl Client for Fake {
    async fn create(&mut self) -> Result<CallToolResult, Error> {
        self.respond(FakeCall::Create).await
    }

    async fn operate(&mut self, operation: Operation) -> Result<CallToolResult, Error> {
        self.respond(FakeCall::Operate(operation)).await
    }

    async fn delete(&mut self) -> Result<CallToolResult, Error> {
        self.respond(FakeCall::Delete).await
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

fn session_fixture() -> (Fake, Sessions<Fake>) {
    let fake = Fake::default();
    let sessions = Sessions::new(profiles(), fake.clone());
    (fake, sessions)
}

async fn create_two_leased_profiles(sessions: &Sessions<Fake>) {
    sessions.create("lease-a", "avd").await.unwrap();
    sessions.create("lease-b", "sim").await.unwrap();
}

async fn assert_foreign_lease_access_is_denied(sessions: &Sessions<Fake>, fake: &Fake) {
    assert_eq!(sessions.create("lease-b", "avd").await, Err(Error::Busy));
    assert_eq!(
        sessions
            .operate("lease-b", "avd", &Operation::Hierarchy {})
            .await
            .unwrap_err(),
        Error::NotOwned
    );
    assert_eq!(sessions.close("lease-a", "sim").await, Err(Error::NotOwned));
    assert_eq!(fake.0.calls.lock().unwrap().len(), 2);
}

async fn exercise_leased_operations(sessions: &Sessions<Fake>) {
    sessions
        .operate("lease-a", "avd", &Operation::Hierarchy {})
        .await
        .unwrap();
    sessions
        .operate(
            "lease-b",
            "sim",
            &Operation::Tap {
                element_id: "fixture".into(),
            },
        )
        .await
        .unwrap();
}

async fn close_leased_profiles(sessions: &Sessions<Fake>, fake: &Fake) {
    sessions.close("lease-a", "avd").await.unwrap();
    sessions.close("lease-b", "sim").await.unwrap();
    assert!(fake.0.stopped.load(Ordering::SeqCst));
}

fn assert_typed_call_history(fake: &Fake) {
    let calls = fake.0.calls.lock().unwrap();
    assert_eq!(calls[0], FakeCall::Create);
    assert_eq!(calls[1], FakeCall::Create);
    assert_eq!(calls[2], FakeCall::Operate(Operation::Hierarchy {}));
    assert_eq!(
        calls[3],
        FakeCall::Operate(Operation::Tap {
            element_id: "fixture".into()
        })
    );
    assert_eq!(calls[4], FakeCall::Delete);
    assert_eq!(calls[5], FakeCall::Delete);
    let profiles = fake.0.started_capabilities.lock().unwrap();
    assert_eq!(profiles[0]["platformName"], "Android");
    assert_eq!(profiles[1]["platformName"], "iOS");
}

async fn assert_uncertain_operations_fence_profile(fake: &Fake, sessions: &Sessions<Fake>) {
    fake.0.transport_lost.store(true, Ordering::SeqCst);
    assert_eq!(
        sessions
            .operate("lease-a", "avd", &Operation::Back {})
            .await
            .unwrap_err(),
        Error::Uncertain
    );
    assert_eq!(
        sessions.create("lease-a", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(
        sessions.close("lease-a", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(fake.0.calls.lock().unwrap().len(), 2);
}

async fn assert_independent_profile_remains_usable(fake: &Fake, sessions: &Sessions<Fake>) {
    fake.0.transport_lost.store(false, Ordering::SeqCst);
    sessions.create("lease-b", "sim").await.unwrap();
    sessions.close("lease-b", "sim").await.unwrap();
}

async fn assert_rejected_operation_preserves_lease(fake: &Fake, sessions: &Sessions<Fake>) {
    fake.0.reject.store(true, Ordering::SeqCst);
    assert_eq!(
        sessions
            .operate("lease-a", "avd", &Operation::Hierarchy {})
            .await
            .unwrap_err(),
        Error::Rejected
    );
    fake.0.reject.store(false, Ordering::SeqCst);
    sessions
        .operate("lease-a", "avd", &Operation::Screenshot {})
        .await
        .unwrap();
}

async fn assert_rejected_delete_keeps_device_fenced(fake: &Fake, sessions: &Sessions<Fake>) {
    fake.0.reject.store(true, Ordering::SeqCst);
    assert_eq!(
        sessions.close("lease-a", "avd").await,
        Err(Error::Uncertain)
    );
    assert!(!fake.0.stopped.load(Ordering::SeqCst));
    assert_eq!(
        sessions.create("lease-b", "avd").await,
        Err(Error::Uncertain)
    );
}

async fn assert_invalid_tap_does_not_dispatch(fake: &Fake, sessions: &Sessions<Fake>) {
    assert_eq!(
        sessions
            .operate(
                "lease-a",
                "avd",
                &Operation::Tap {
                    element_id: "../foreign".into()
                },
            )
            .await
            .unwrap_err(),
        Error::InvalidOperation
    );
    assert_eq!(fake.0.calls.lock().unwrap().len(), 1);
}

async fn assert_valid_operation_preserves_lease(fake: &Fake, sessions: &Sessions<Fake>) {
    sessions
        .operate("lease-a", "avd", &Operation::Back {})
        .await
        .unwrap();
    assert_eq!(
        fake.0.calls.lock().unwrap()[1],
        FakeCall::Operate(Operation::Back {})
    );
}

async fn wait_for_dispatch(fake: &Fake) {
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        fake.0.dispatched.notified(),
    )
    .await
    .unwrap();
}

async fn start_pending_profile_creation(
    sessions: &Arc<Sessions<Fake>>,
    fake: &Fake,
) -> tokio::task::JoinHandle<Result<(), Error>> {
    fake.0.pause.store(true, Ordering::SeqCst);
    let sessions = Arc::clone(sessions);
    let pending = tokio::spawn(async move { sessions.create("lease-a", "avd").await });
    wait_for_dispatch(fake).await;
    pending
}

async fn assert_unrelated_profile_can_start(sessions: &Sessions<Fake>) {
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        sessions.create("lease-b", "sim"),
    )
    .await
    .unwrap()
    .unwrap();
}

async fn assert_cancelled_creation_keeps_profile_fenced(
    sessions: &Sessions<Fake>,
    pending: tokio::task::JoinHandle<Result<(), Error>>,
) {
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    assert_eq!(
        sessions.create("lease-b", "avd").await,
        Err(Error::Uncertain)
    );
}

async fn assert_cancelled_operation_fences_device(
    sessions: &Sessions<Fake>,
    fake: &Fake,
    job: tokio::task::JoinHandle<Result<CallToolResult, Error>>,
) {
    assert_eq!(sessions.create("lease-b", "avd").await, Err(Error::Busy));
    job.abort();
    assert!(job.await.unwrap_err().is_cancelled());
    assert_eq!(
        sessions.create("lease-b", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(
        sessions.close("lease-a", "avd").await,
        Err(Error::Uncertain)
    );
    assert_eq!(fake.0.calls.lock().unwrap().len(), 2);
}

async fn assert_other_device_works_after_cancellation(fake: &Fake, sessions: &Sessions<Fake>) {
    fake.0.pause.store(false, Ordering::SeqCst);
    sessions.create("lease-b", "sim").await.unwrap();
    sessions.close("lease-b", "sim").await.unwrap();
}

fn assert_reservation_stores_only_profile_ids(path: &std::path::Path) {
    let snapshot = std::fs::read_to_string(path).unwrap();
    assert!(snapshot.contains("\"avd\""));
    assert!(!snapshot.contains("lease-a"));
    assert!(!snapshot.contains("lease-b"));
    assert!(!snapshot.contains("https://"));
}

fn assert_second_hand_cannot_lock(path: &std::path::Path, fake: &Fake) {
    assert!(matches!(
        Sessions::with_state_file(profiles(), fake.clone(), path.to_path_buf()),
        Err(Error::Busy)
    ));
}

async fn assert_restart_preserves_uncertain_fence(
    path: &std::path::Path,
    fake: &Fake,
) -> Sessions<Fake> {
    let restarted =
        Sessions::with_state_file(profiles(), fake.clone(), path.to_path_buf()).unwrap();
    assert_eq!(
        restarted.create("other-lease", "avd").await,
        Err(Error::Uncertain)
    );
    restarted
}

async fn assert_other_profile_works_after_restart(
    sessions: &Sessions<Fake>,
    path: &std::path::Path,
) {
    sessions.create("second-lease", "sim").await.unwrap();
    sessions.close("second-lease", "sim").await.unwrap();
    assert!(std::fs::read_to_string(path).unwrap().contains("\"avd\""));
}

fn reconcile_verified_reservation(path: &std::path::Path) {
    std::fs::write(path, r#"{"version":1,"reserved":[]}"#).unwrap();
}

#[tokio::test]
async fn lease_ids_and_profiles_cannot_cross_sessions() {
    let (fake, sessions) = session_fixture();
    create_two_leased_profiles(&sessions).await;
    assert_foreign_lease_access_is_denied(&sessions, &fake).await;
    exercise_leased_operations(&sessions).await;
    close_leased_profiles(&sessions, &fake).await;
    sessions.create("lease-b", "avd").await.unwrap();
    assert_typed_call_history(&fake);
}
#[tokio::test]
async fn pending_remote_create_does_not_block_unrelated_device_admission() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reservations.json");
    let fake = Fake::default();
    let sessions =
        Arc::new(Sessions::with_state_file(profiles(), fake.clone(), path.clone()).unwrap());
    let pending = start_pending_profile_creation(&sessions, &fake).await;
    fake.0.pause.store(false, Ordering::SeqCst);
    assert_unrelated_profile_can_start(&sessions).await;
    assert_cancelled_creation_keeps_profile_fenced(&sessions, pending).await;
    sessions.close("lease-b", "sim").await.unwrap();
    assert_reservation_stores_only_profile_ids(&path);
    drop(sessions);
    let restarted = assert_restart_preserves_uncertain_fence(&path, &fake).await;
    assert_other_profile_works_after_restart(&restarted, &path).await;
}

#[tokio::test]
async fn ambiguous_transport_failure_never_replays_or_frees_profile() {
    let (fake, sessions) = session_fixture();
    sessions.create("lease-a", "avd").await.unwrap();
    assert_uncertain_operations_fence_profile(&fake, &sessions).await;
    assert_independent_profile_remains_usable(&fake, &sessions).await;
}
#[tokio::test]
async fn confirmed_rejection_preserves_lease_but_failed_delete_is_not_success() {
    let (fake, sessions) = session_fixture();
    sessions.create("lease-a", "avd").await.unwrap();
    assert_rejected_operation_preserves_lease(&fake, &sessions).await;
    assert_rejected_delete_keeps_device_fenced(&fake, &sessions).await;
}

#[tokio::test]
async fn invalid_operation_is_rejected_before_the_leased_client_is_taken() {
    let (fake, sessions) = session_fixture();
    sessions.create("lease-a", "avd").await.unwrap();
    assert_invalid_tap_does_not_dispatch(&fake, &sessions).await;
    assert_valid_operation_preserves_lease(&fake, &sessions).await;
}

#[tokio::test]
async fn cancelled_dispatched_call_does_not_release_or_replay_device() {
    let (fake, sessions) = session_fixture();
    let sessions = Arc::new(sessions);
    sessions.create("lease-a", "avd").await.unwrap();
    fake.0.pause.store(true, Ordering::SeqCst);
    let job = tokio::spawn({
        let sessions = sessions.clone();
        async move {
            sessions
                .operate("lease-a", "avd", &Operation::Back {})
                .await
        }
    });
    wait_for_dispatch(&fake).await;
    assert_cancelled_operation_fences_device(&sessions, &fake, job).await;
    assert_other_device_works_after_cancellation(&fake, &sessions).await;
}

#[tokio::test]
async fn durable_reservation_survives_crash_and_blocks_overlapping_hand() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("appium-reservations.json");
    let fake = Fake::default();
    let first = Sessions::with_state_file(profiles(), fake.clone(), path.clone()).unwrap();
    first.create("first-lease", "avd").await.unwrap();
    assert_reservation_stores_only_profile_ids(&path);
    assert_second_hand_cannot_lock(&path, &fake);
    drop(first);
    let restarted = assert_restart_preserves_uncertain_fence(&path, &fake).await;
    assert_other_profile_works_after_restart(&restarted, &path).await;
    drop(restarted);
    reconcile_verified_reservation(&path);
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
