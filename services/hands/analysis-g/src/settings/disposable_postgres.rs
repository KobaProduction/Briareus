//! Native, socket-only acceptance of the owner vocabulary store. No Hand is started.
use super::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
};

const SCRATCH: &str = "BRIAREUS_ANALYZER_G_PG_FIXTURE_ROOT";
const PHASE: &str = "BRIAREUS_ANALYZER_G_PG_FIXTURE_PHASE";
const SSD_VALIDATION: &str = "/workspace/caches/server/data/validation";
const PG_PORT: u16 = 5432;
const ROLE: &str = "analyzer_pg_fixture";
const WORKER: &str = "settings::disposable_postgres::postgres_owner_state_worker";

struct Cluster {
    root: PathBuf,
    bin: PathBuf,
}

fn checked_root() -> PathBuf {
    let supplied =
        PathBuf::from(std::env::var_os(SCRATCH).expect("explicit SSD fixture directory"));
    let root = supplied.canonicalize().unwrap();
    assert_eq!(root, supplied);
    assert_eq!(root.parent(), Some(Path::new(SSD_VALIDATION)));
    let name = root.file_name().unwrap().to_str().unwrap();
    let suffix = name.strip_prefix("pg592.").unwrap();
    assert_eq!(suffix.len(), 6);
    assert!(suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    assert_eq!(root.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    root
}

impl Cluster {
    fn init() -> Self {
        let root = checked_root();
        let bin = PathBuf::from(std::env::var_os("BRIAREUS_TEST_PG_BIN_DIR").unwrap());
        assert!(bin.is_absolute());
        let fixture = Self { root, bin };
        fs::create_dir(fixture.socket()).unwrap();
        fs::set_permissions(fixture.socket(), fs::Permissions::from_mode(0o700)).unwrap();
        fixture.initialize_database();
        fixture
    }

    fn initialize_database(&self) {
        let output = self
            .pg("initdb")
            .args([
                "--auth=trust",
                "--locale=C",
                "--encoding=UTF8",
                "--username",
                ROLE,
                "-D",
            ])
            .arg(self.data())
            .output()
            .unwrap();
        assert_success("initdb", output);
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn socket(&self) -> PathBuf {
        self.root.join("sock")
    }

    fn pg(&self, name: &str) -> Command {
        let mut command = Command::new(self.bin.join(name));
        let lib = PathBuf::from(std::env::var_os("BRIAREUS_TEST_PG_LIB_DIR").unwrap());
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.root)
            .env("LC_ALL", "C")
            .env("LD_LIBRARY_PATH", &lib)
            .env("LD_PRELOAD", lib.join("libnss_wrapper.so"))
            .env("NSS_WRAPPER_PASSWD", self.root.join("passwd"))
            .env("NSS_WRAPPER_GROUP", self.root.join("group"));
        command
    }

    fn start(&self) -> u32 {
        let socket = self.socket();
        let options = format!(
            "-c listen_addresses='' -c unix_socket_directories={} -c unix_socket_permissions=0700 -p {PG_PORT}",
            socket.display()
        );
        let output = self
            .pg("pg_ctl")
            .arg("-D")
            .arg(self.data())
            .args(["-w", "-t", "15", "-o", &options, "-l"])
            .arg(self.root.join("postgres.log"))
            .arg("start")
            .output()
            .unwrap();
        assert_success("pg_ctl start", output);
        postmaster_pid(&self.data()).expect("started postmaster PID")
    }

    fn stop_command(&self) -> std::io::Result<Output> {
        self.pg("pg_ctl")
            .arg("-D")
            .arg(self.data())
            .args(["-w", "-t", "15", "-m", "fast", "stop"])
            .output()
    }

    fn stop(&self, pid: u32) {
        assert_success("pg_ctl stop", self.stop_command().unwrap());
        assert!(postmaster_pid(&self.data()).is_none());
        assert!(!socket_file(&self.socket()).exists());
        assert!(
            !self
                .socket()
                .join(format!(".s.PGSQL.{PG_PORT}.lock"))
                .exists()
        );
        for _ in 0..50 {
            if !process_running(pid) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("fixture postmaster {pid} still running");
    }

    fn child(&self, phase: &str) {
        let output = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env(SCRATCH, &self.root)
            .env(PHASE, phase)
            .args(["--exact", WORKER, "--ignored", "--nocapture"])
            .output()
            .unwrap();
        let stdout = assert_success(phase, output);
        assert!(stdout.contains(&format!("completed disposable vocabulary phase {phase}")));
        print!("{stdout}");
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        if postmaster_pid(&self.data()).is_some() {
            let _ = self.stop_command();
        }
    }
}

fn assert_success(label: &str, output: Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{label}: {stdout}\n{stderr}");
    stdout.into_owned()
}

fn postmaster_pid(data: &Path) -> Option<u32> {
    fs::read_to_string(data.join("postmaster.pid"))
        .ok()?
        .lines()
        .next()?
        .parse()
        .ok()
}

fn process_running(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|line| {
            line.rsplit_once(") ")
                .and_then(|(_, fields)| fields.chars().next())
        })
        .is_some_and(|state| state != 'Z' && state != 'X')
}

fn socket_file(dir: &Path) -> PathBuf {
    dir.join(format!(".s.PGSQL.{PG_PORT}"))
}

async fn connect_fixture(socket: &Path) -> PgPool {
    assert!(socket_file(socket).exists());
    let options = PgConnectOptions::new_without_pgpass()
        .socket(socket)
        .port(PG_PORT)
        .username(ROLE)
        .database("postgres");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(4))
        .connect_with(options)
        .await
        .unwrap();
    assert_socket_only(&pool, socket).await;
    pool
}

async fn assert_socket_only(pool: &PgPool, socket: &Path) {
    let options: (String, String, bool) = sqlx::query_as(
        "SELECT current_setting('listen_addresses'), current_setting('unix_socket_directories'), inet_server_addr() IS NULL",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        options,
        (String::new(), socket.to_string_lossy().into_owned(), true)
    );
}

async fn expect_setting(store: &Store, mode: VocabularyMode) {
    assert_eq!(store.read().await.unwrap().vocabulary, mode);
}

async fn update_setting(store: &Store, vocabulary: VocabularyMode) {
    assert_eq!(
        store
            .update(Update { vocabulary })
            .await
            .unwrap()
            .vocabulary,
        vocabulary
    );
}

async fn expect_invalid_vocabulary(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    let rejected = sqlx::query(
        "UPDATE analysis_g.public_vocabulary SET vocabulary='invalid_fixture_value' WHERE id=1",
    )
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert_check_constraint(&rejected);
    tx.rollback().await.unwrap();
}

fn assert_check_constraint(rejected: &sqlx::Error) {
    assert_eq!(
        rejected
            .as_database_error()
            .and_then(|e| e.code())
            .as_deref(),
        Some("23514")
    );
}

async fn verify_restored(pool: &PgPool, store: &Store) {
    expect_setting(store, VocabularyMode::Standard).await;
    update_setting(store, VocabularyMode::Command).await;
    expect_invalid_vocabulary(pool).await;
    expect_setting(store, VocabularyMode::Command).await;
}

async fn save_fixture_vocabulary(store: &Store) {
    expect_setting(store, VocabularyMode::Command).await;
    update_setting(store, VocabularyMode::Standard).await;
    expect_setting(store, VocabularyMode::Standard).await;
}

const LEGACY_GUIDANCE_SCHEMA: &str = "CREATE SCHEMA analysis_g;
             CREATE TABLE analysis_g.schema_version(version INTEGER PRIMARY KEY);
             INSERT INTO analysis_g.schema_version VALUES(1);
             CREATE TABLE analysis_g.public_vocabulary(
               id INTEGER PRIMARY KEY CHECK(id=1), revision BIGINT NOT NULL CHECK(revision > 0),
               vocabulary TEXT NOT NULL CHECK(vocabulary IN ('command','standard')));
             INSERT INTO analysis_g.public_vocabulary VALUES(1,7,'command');
             CREATE TABLE analysis_g.guidance(
               owner_key TEXT NOT NULL, target TEXT NOT NULL,
               revision BIGINT NOT NULL CHECK(revision > 0), entries TEXT NOT NULL,
               PRIMARY KEY(owner_key,target));
             INSERT INTO analysis_g.guidance VALUES('fixture-owner','*',4,'[{\"name\":\"old\",\"kind\":\"prompt\",\"text\":\"saved\",\"enabled\":true}]');
             CREATE TABLE analysis_g.guidance_audit(
               changed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
               owner_key TEXT NOT NULL, target TEXT NOT NULL,
               revision BIGINT NOT NULL, entry_count INTEGER NOT NULL,
               event_id BIGSERIAL PRIMARY KEY);
             INSERT INTO analysis_g.guidance_audit(owner_key,target,revision,entry_count)
               VALUES('fixture-owner','*',4,0);";

async fn seed_legacy_schema(pool: &PgPool) {
    // Recreate retired tables to verify that the upgrade removes them.
    sqlx::raw_sql(LEGACY_GUIDANCE_SCHEMA)
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_no_revision_columns(pool: &PgPool) {
    for table in ["public_vocabulary"] {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM information_schema.columns
             WHERE table_schema='analysis_g' AND table_name=$1 AND column_name='revision'",
        )
        .bind(table)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(count, 0, "{table} still contains revision");
    }
}

async fn assert_retired_tables_absent(pool: &PgPool) {
    let retired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_tables WHERE schemaname='analysis_g'
         AND tablename IN ('guidance','guidance_audit')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(retired, 0);
}
async fn assert_migrated_guidance(pool: &PgPool, phase: &str) {
    assert_retired_tables_absent(pool).await;
    let text: String = sqlx::query_scalar(
        "SELECT entries::jsonb->0->>'text' FROM analysis_g.agent_guidance
         WHERE owner_key='fixture-owner' AND target=''",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(text, "saved");
    let audit_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM analysis_g.agent_guidance_events")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(audit_count, if phase == "save" { 1 } else { 3 });
}

async fn assert_migrated_schema(pool: &PgPool, phase: &str) {
    let version: i32 = sqlx::query_scalar("SELECT version FROM analysis_g.schema_version")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, 2);
    assert_no_revision_columns(pool).await;
    assert_migrated_guidance(pool, phase).await;
}

async fn assert_migrated_writes(pool: &PgPool, store: &Store) {
    crate::guidance::verify_migrated_postgres_guidance(store).await;
    let audit_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM analysis_g.agent_guidance_events")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(audit_count, 3);
}

async fn run_postgres_phase(phase: &str) {
    let pool = connect_fixture(&checked_root().join("sock")).await;
    if phase == "save" {
        seed_legacy_schema(&pool).await;
    }
    prepare_postgres(&pool, VocabularyMode::Command)
        .await
        .unwrap();
    assert_migrated_schema(&pool, phase).await;
    let store = Store::Postgres(pool.clone());
    if phase == "save" {
        assert_migrated_writes(&pool, &store).await;
    }
    match phase {
        "save" => save_fixture_vocabulary(&store).await,
        "restore" => verify_restored(&pool, &store).await,
        _ => panic!("unknown disposable fixture phase"),
    }
    pool.close().await;
}

#[tokio::test]
#[ignore = "one child of the explicit disposable Unix-only PostgreSQL test"]
async fn postgres_owner_state_worker() {
    let Ok(phase) = std::env::var(PHASE) else {
        return;
    };
    run_postgres_phase(&phase).await;
    println!("completed disposable vocabulary phase {phase}");
}

#[test]
#[ignore = "requires explicit disposable PostgreSQL 15 binaries and private SSD socket fixture"]
fn owner_vocabulary_survives_postgres_and_client_process_restart() {
    let fixture = Cluster::init();
    let before = fixture.start();
    fixture.child("save");
    fixture.stop(before);
    let after = fixture.start();
    fixture.child("restore");
    fixture.stop(after);
    println!(
        "disposable postmasters {before} and {after} stopped; socket, lock and pidfile absent"
    );
}
