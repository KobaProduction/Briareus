use super::*;

#[cfg(unix)]
fn fixture_control_directory(dir: &TempDir) -> std::path::PathBuf {
    let control = dir.path().join("control");
    std::fs::create_dir_all(control.join("workers")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(control.join("worker-control.fifo"))
            .status()
            .unwrap()
            .success()
    );
    control
}

#[cfg(unix)]
fn fixture_supervisor(
    dir: &TempDir,
) -> (
    briareus_ghidra::supervisor::Supervisor,
    std::path::PathBuf,
    std::path::PathBuf,
    std::fs::File,
) {
    use briareus_ghidra::supervisor::Supervisor;
    let control = fixture_control_directory(dir);
    let fifo = control.join("worker-control.fifo");
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();
    let pid_path = control.join("workers/worker-0.pid");
    std::fs::write(&pid_path, "100\n").unwrap();
    (Supervisor::new(&control).unwrap(), pid_path, fifo, reader)
}

#[cfg(unix)]
async fn assert_unconfirmed_restart_is_uncertain(
    pool: &ProjectPool,
    supervisor: &briareus_ghidra::supervisor::Supervisor,
    id: &str,
    reader: &mut std::io::BufReader<std::fs::File>,
) {
    use std::io::BufRead;
    let result = pool
        .control_worker(briareus_ghidra::projects::WorkerControl {
            supervisor,
            index: 0,
            action: "recover",
            heap: None,
            timeout: Duration::from_millis(100),
        })
        .await;
    assert!(matches!(result, Err(EngineError::OutcomeUnknown)));
    let mut command = String::new();
    reader.read_line(&mut command).unwrap();
    assert_eq!(command, "restart 0\n");
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "uncertain");
}

#[cfg(unix)]
fn simulate_verified_generation_change(
    state: &Arc<Fixture>,
    pid_path: &std::path::Path,
) -> tokio::task::JoinHandle<()> {
    let pid = pid_path.to_path_buf();
    let worker = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        *worker.project.lock().await = None;
        std::fs::write(pid, "101\n").unwrap();
    })
}

#[cfg(unix)]
async fn assert_new_pid_reconciles_exactly_once(
    pool: &ProjectPool,
    supervisor: &briareus_ghidra::supervisor::Supervisor,
    pid_path: &std::path::Path,
    state: &Arc<Fixture>,
) {
    let changed = simulate_verified_generation_change(state, pid_path);
    let result = pool
        .control_worker(briareus_ghidra::projects::WorkerControl {
            supervisor,
            index: 0,
            action: "recover",
            heap: None,
            timeout: Duration::from_secs(2),
        })
        .await
        .unwrap();
    changed.await.unwrap();
    assert_eq!(result["recovered"], true);
    assert_eq!(result["pid"], 101);
}

#[cfg(unix)]
fn assert_supervisor_fifo_did_not_replay(fifo: &std::path::Path) {
    use std::{
        io::{BufRead, BufReader},
        os::unix::fs::OpenOptionsExt,
    };
    let mut reader = BufReader::new(
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo)
            .unwrap(),
    );
    let mut command = String::new();
    assert_eq!(
        reader.read_line(&mut command).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_requires_new_pid_before_releasing_project() {
    use std::io::BufReader;
    let (directory, state, pool, server) = setup(false).await;
    let (supervisor, pid_path, fifo, reader) = fixture_supervisor(&directory);
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    let mut reader = BufReader::new(reader);
    assert_unconfirmed_restart_is_uncertain(&pool, &supervisor, id, &mut reader).await;
    assert_new_pid_reconciles_exactly_once(&pool, &supervisor, &pid_path, &state).await;
    assert!(reader.buffer().is_empty());
    assert_supervisor_fifo_did_not_replay(&fifo);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "available");
    server.abort();
}
