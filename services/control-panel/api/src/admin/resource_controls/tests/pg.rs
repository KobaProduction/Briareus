//! Private, disposable Unix-socket cluster only. No DATABASE_URL or service name accepted.
use super::{Store, Target, edit, limits, scope};
use crate::database::Database;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

struct Pg {
    root: tempfile::TempDir,
    tool: PathBuf,
}
impl Pg {
    fn new() -> Self {
        let bin = PathBuf::from(
            std::env::var_os("BRIAREUS_TEST_PG_BIN_DIR").expect("local PostgreSQL binaries"),
        );
        let root = tempfile::Builder::new()
            .prefix("briareus-resource-pg-")
            .tempdir_in("/tmp")
            .unwrap();
        initialize(&bin, root.path());
        let pg = Self {
            root,
            tool: bin.join("pg_ctl"),
        };
        pg.launch();
        pg
    }
    fn launch(&self) {
        let opts = format!(
            "-c listen_addresses='' -c unix_socket_directories={} -p 5432",
            self.root.path().join("socket").display()
        );
        run(Command::new(&self.tool)
            .arg("-D")
            .arg(self.root.path().join("data"))
            .arg("-o")
            .arg(opts)
            .arg("-l")
            .arg(self.root.path().join("log"))
            .args(["-w", "start"]));
    }
    async fn database(&self) -> Database {
        let options = PgConnectOptions::new_without_pgpass()
            .username("postgres")
            .database("postgres")
            .socket(self.root.path().join("socket"))
            .port(5432);
        Database::Postgres(
            PgPoolOptions::new()
                .max_connections(4)
                .connect_with(options)
                .await
                .unwrap(),
        )
    }
}
fn initialize(bin: &Path, root: &Path) {
    std::fs::create_dir(root.join("socket")).unwrap();
    let data = root.join("data");
    run(Command::new(bin.join("initdb"))
        .args([
            "--no-instructions",
            "-U",
            "postgres",
            "--auth-local=trust",
            "--auth-host=reject",
            "-D",
        ])
        .arg(data));
}
fn run(c: &mut Command) {
    let output = c.output().expect("start fixture subprocess");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
fn stop(tool: &Path, root: &Path) -> bool {
    Command::new(tool)
        .arg("-D")
        .arg(root.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .is_ok_and(|v| v.status.success())
}
impl Drop for Pg {
    fn drop(&mut self) {
        if !stop(&self.tool, self.root.path()) {
            let placeholder = tempfile::tempdir().unwrap();
            let retained = std::mem::replace(&mut self.root, placeholder).keep();
            eprintln!(
                "Fixture shutdown not confirmed; kept {}",
                retained.display()
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires explicit disposable local PostgreSQL toolchain"]
async fn postgres_resource_controls_preserve_core_and_node_scope() {
    let pg = Pg::new();
    let db = pg.database().await;
    db.migrate().await.unwrap();
    let store = Store::open(&db).await.unwrap();
    let here = scope("node-a");
    store.save(&here, "fixture-actor", &edit(0)).await.unwrap();
    assert!(store.get(&scope("node-b")).await.unwrap().is_none());
    assert!(store.save(&here, "fixture-actor", &edit(0)).await.is_err());
    let other = super::Scope {
        node: "node-a",
        target: Target::ProviderSerena,
    };
    assert!(store.get(&other).await.unwrap().is_none());
    drop(store);
    db.migrate().await.unwrap();
    verify_saved_and_audit(&db).await;
    db.close().await;
}
async fn verify_saved_and_audit(db: &Database) {
    let reopened = Store::open(db).await.unwrap();
    assert_eq!(
        reopened
            .get(&scope("node-a"))
            .await
            .unwrap()
            .unwrap()
            .limits,
        limits()
    );
    verify_actor(db).await;
}
async fn verify_actor(db: &Database) {
    let Database::Postgres(pool) = db else {
        panic!("not fixture PostgreSQL")
    };
    let row: (i64, String) =
        sqlx::query_as("SELECT count(*),max(actor) FROM control_panel_resources.drafts")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(row, (1, "fixture-actor".to_string()));
}

#[tokio::test]
#[ignore = "requires explicit disposable local PostgreSQL toolchain"]
async fn postgres_resource_controls_refuses_search_path_capture() {
    let pg = Pg::new();
    let pool = conflicting_search_path(&pg).await;
    let db = Database::Postgres(pool.clone());
    db.migrate().await.unwrap();
    assert!(Store::open(&db).await.is_err());
    let created: bool =
        sqlx::query_scalar("SELECT to_regnamespace('control_panel_resources') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!created);
    db.migrate().await.unwrap();
    db.close().await;
}

async fn conflicting_search_path(pg: &Pg) -> sqlx::PgPool {
    let opts = PgConnectOptions::new_without_pgpass()
        .username("postgres")
        .database("postgres")
        .socket(pg.root.path().join("socket"))
        .port(5432)
        .options([("search_path", "control_panel_resources,public")]);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap()
}
