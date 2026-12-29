#![cfg(unix)]
use super::*;
use briareus_ghidra::projects::ProjectCall;
use briareus_ghidra::supervisor::Supervisor;
use tokio::{sync::Notify, task::JoinHandle, time::timeout};

const LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Analysis {
    started: Notify,
    finish: Notify,
    pause_inventory: AtomicBool,
    listing: Notify,
    resume: Notify,
}

impl Analysis {
    async fn inventory(self: Arc<Self>) -> Json<Value> {
        if self.pause_inventory.swap(false, Ordering::SeqCst) {
            self.listing.notify_one();
            self.resume.notified().await;
        }
        Json(json!([]))
    }

    async fn run(self: Arc<Self>) -> Json<Value> {
        self.started.notify_one();
        self.finish.notified().await;
        Json(json!({"success": true}))
    }

    async fn start(&self, pool: ProjectPool, id: String) -> JoinHandle<Value> {
        let task = tokio::spawn(async move {
            let query = Default::default();
            let call = ProjectCall::get("/analysis", &query, Duration::from_secs(30));
            pool.call(&id, call).await.unwrap()
        });
        timeout(LIMIT, self.started.notified()).await.unwrap();
        task
    }
}

struct Pair {
    first: Arc<Fixture>,
    root: TempDir,
    pool: ProjectPool,
    analysis: Arc<Analysis>,
    servers: [JoinHandle<()>; 2],
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.analysis.finish.notify_one();
        for server in &self.servers {
            server.abort();
        }
    }
}

impl Pair {
    fn engines(root: &TempDir, first: Engine, second: Engine) -> Vec<Engine> {
        let control = supervision::fixture_control_directory(root);
        let supervisor = Supervisor::new(&control).unwrap();
        [first, second]
            .into_iter()
            .enumerate()
            .map(|(index, engine)| {
                let path = control.join(format!("workers/worker-{index}.pid"));
                std::fs::write(path, (100 + index).to_string()).unwrap();
                engine.with_worker_fence(supervisor.clone(), index).unwrap()
            })
            .collect()
    }

    fn routers(root: &TempDir, analysis: &Arc<Analysis>, first: Arc<Fixture>) -> (Router, Router) {
        let handler = analysis.clone();
        let router = |fixture| {
            let inventory = analysis.clone();
            lifecycle_fixture_router(fixture)
                .route("/list_projects", get(move || inventory.inventory()))
        };
        (
            router(first).route("/analysis", get(move || handler.run())),
            router(lifecycle_fixture_state(root.path().into(), false)),
        )
    }

    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let storage = ProjectStorage::new(root.path()).unwrap();
        let analysis = Arc::new(Analysis::default());
        let fixture = lifecycle_fixture_state(root.path().into(), false);
        let (busy, idle) = Self::routers(&root, &analysis, fixture.clone());
        let (first, a) = fixture_engine(busy).await;
        let (second, b) = fixture_engine(idle).await;
        let engines = Self::engines(&root, first, second);
        let pool = ProjectPool::connect_with_storage(engines, Some(storage))
            .await
            .unwrap();
        Self {
            first: fixture,
            root,
            pool,
            analysis,
            servers: [a, b],
        }
    }

    async fn create(&self, name: &str) -> String {
        self.pool.create_project(name, "").await.unwrap()["project_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn projects(&self) -> (String, String) {
        let active = self.create("working").await;
        let closed = self.create("test-old").await;
        self.pool.close_project(&closed).await.unwrap();
        std::fs::write(self.root.path().join("test-old.rep/keep"), "saved").unwrap();
        (active, closed)
    }

    async fn pause_rename(&self, id: String) -> JoinHandle<Result<Value, EngineError>> {
        let pool = self.pool.clone();
        self.analysis.pause_inventory.store(true, Ordering::SeqCst);
        let rename = tokio::spawn(async move { pool.rename_project(&id, "changed").await });
        timeout(LIMIT, self.analysis.listing.notified())
            .await
            .unwrap();
        rename
    }
}

async fn reject_conflicts(pool: &ProjectPool, active: &str, closed: &str) {
    assert!(matches!(
        pool.rename_project(active, "other").await,
        Err(EngineError::CallerRejected(message)) if message.contains("Close the project")
    ));
    assert!(matches!(
        pool.rename_project(closed, "working").await,
        Err(EngineError::CallerRejected(message)) if message.contains("already exists")
    ));
    assert!(pool.delete_project(closed).await.is_err());
    assert!(pool.create_project("another", "").await.is_err());
}

#[tokio::test]
async fn rename_closed_project_during_unrelated_analysis() {
    let pair = Pair::new().await;
    let (active, closed) = pair.projects().await;
    let pool = &pair.pool;
    let task = pair.analysis.start(pool.clone(), active.clone()).await;
    let before = pool.session_info(&active).await.unwrap();
    assert_eq!(before["running"], true);
    reject_conflicts(pool, &active, &closed).await;
    timeout(LIMIT, assert_renamed(pool, &closed, pair.root.path()))
        .await
        .unwrap();
    assert_eq!(pool.session_info(&active).await.unwrap(), before);
    pair.analysis.finish.notify_one();
    assert_eq!(task.await.unwrap()["success"], true);
    assert_eq!(
        pool.session_info(&active).await.unwrap()["session"],
        "active"
    );
}

#[tokio::test]
async fn rename_protects_routing_and_rechecks_destination_after_inventory() {
    let pair = Pair::new().await;
    let (_, closed) = pair.projects().await;
    let rename = pair.pause_rename(closed.clone()).await;
    assert!(matches!(
        pair.pool.open_project(&closed).await,
        Err(EngineError::CallerRejected(message)) if message.contains("routing")
    ));
    let other = pair.root.path().join("changed.gpr");
    std::fs::write(&other, "other").unwrap();
    pair.analysis.resume.notify_one();
    assert!(matches!(
        rename.await.unwrap(),
        Err(EngineError::CallerRejected(_))
    ));
    assert_eq!(std::fs::read(other).unwrap(), b"other");
    assert!(pair.root.path().join("test-old.gpr").is_file());
}

#[tokio::test]
async fn cancelled_analysis_keeps_uncertain_worker_fenced_for_rename() {
    let pair = Pair::new().await;
    let (active, closed) = pair.projects().await;
    let task = pair.analysis.start(pair.pool.clone(), active.clone()).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let info = pair.pool.session_info(&active).await.unwrap();
    assert_eq!(info["session"], "uncertain");
    assert!(matches!(
        pair.pool.rename_project(&closed, "changed").await,
        Err(EngineError::Rejected(message)) if message.contains("uncertain")
    ));
    assert!(pair.root.path().join("test-old.gpr").is_file());
    assert!(!pair.root.path().join("changed.gpr").exists());
}

#[tokio::test]
async fn disallow_creation_inside_an_existing_or_future_repository() {
    let pair = Pair::new().await;
    let outer = pair.create("outer").await;
    pair.pool.close_project(&outer).await.unwrap();
    for parent in ["outer.rep", "outer.rep/data", "missing/new.rep/data"] {
        assert!(pair.pool.create_project("nested", parent).await.is_err());
    }
    assert_eq!(pair.first.creates.load(Ordering::SeqCst), 1);
}

async fn start_saves(pair: &Pair) -> briareus_ghidra::scheduling::Schedule {
    use briareus_ghidra::{scheduling, session_settings::SessionSettings};
    let settings = SessionSettings::open(pair.root.path(), 0.).unwrap();
    let schedule = scheduling::start(&pair.pool, Some(&settings), Arc::new(|_, _| {}), None)
        .await
        .unwrap()
        .unwrap();
    let mut policy = settings.policy().unwrap();
    policy.autosave_enabled = true;
    policy.autosave_delay_seconds = 1;
    settings.update(0., Some((0, policy))).unwrap();
    schedule
}

#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn rename_during_unrelated_autosave() {
    super::scheduler::assert_test_database();
    let pair = Pair::new().await;
    let schedule = start_saves(&pair).await;
    let (active, closed) = pair.projects().await;
    let gate = Arc::new(SaveBarrier::default());
    *pair.first.paused_save.lock().await = Some(gate.clone());
    super::autosave::send(&pair.pool, &active, "/set_comment").await;
    timeout(LIMIT, gate.started.notified()).await.unwrap();
    timeout(LIMIT, assert_renamed(&pair.pool, &closed, pair.root.path()))
        .await
        .unwrap();
    gate.resume.notify_one();
    schedule.shutdown().await;
}

async fn pause_release(
    pair: &Pair,
    id: &str,
) -> (Arc<SaveBarrier>, JoinHandle<briareus_scheduler::Outcome>) {
    use briareus_scheduler::{Job, Plan};
    let gate = Arc::new(SaveBarrier::default());
    *pair.first.paused_save.lock().await = Some(gate.clone());
    let pool = pair.pool.clone();
    let mut job = Job::new("save_and_close", id, Plan::Idle { seconds: 60 }).unwrap();
    job.generation = pool.activity.generation(id).unwrap();
    job.manual = true;
    let release = tokio::spawn(async move { pool.expire_project(&job, LIMIT).await });
    timeout(LIMIT, gate.started.notified()).await.unwrap();
    (gate, release)
}

async fn shutdown_while_releasing(pair: &Pair, first: &str) -> Value {
    let (gate, release) = pause_release(pair, first).await;
    let deadline = tokio::time::Instant::now() + LIMIT;
    let shutdown = pair.pool.shutdown_sessions_until(deadline);
    tokio::pin!(shutdown);
    assert!(
        timeout(Duration::from_millis(80), &mut shutdown)
            .await
            .is_err()
    );
    gate.resume.notify_one();
    assert!(matches!(
        release.await.unwrap(),
        briareus_scheduler::Outcome::Done
    ));
    shutdown.await
}

#[tokio::test]
async fn shutdown_waits_for_routing_after_http_grace_and_closes_second_project() {
    let pair = Pair::new().await;
    let first = pair.create("releasing").await;
    let second = pair.create("free").await;
    let report = shutdown_while_releasing(&pair, &first).await;
    assert_eq!(report["closed_workers"], json!([1]));
    assert_eq!(report["complete"], true);
    assert_eq!(
        pair.pool.session_info(&second).await.unwrap()["session"],
        "available"
    );
}

#[tokio::test]
async fn shutdown_routing_wait_is_bounded_even_when_release_remains_blocked() {
    let pair = Pair::new().await;
    let first = pair.create("blocked").await;
    let (gate, release) = pause_release(&pair, &first).await;
    for budget in [Duration::ZERO, Duration::from_millis(50)] {
        let shutdown = pair
            .pool
            .shutdown_sessions_until(tokio::time::Instant::now() + budget);
        let report = timeout(Duration::from_millis(500), shutdown).await.unwrap();
        assert_eq!(report["complete"], false);
        assert_eq!(report["reason"], "shutdown_routing_timeout");
    }
    gate.resume.notify_one();
    assert!(matches!(
        release.await.unwrap(),
        briareus_scheduler::Outcome::Done
    ));
    assert_eq!(pair.first.saves.load(Ordering::SeqCst), 1);
}
