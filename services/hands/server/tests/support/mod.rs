use briareus_server::{process::ProcessRuntime, settings::Settings, workspace::Workspace};
use std::time::Duration;

pub fn fixture() -> (tempfile::TempDir, ProcessRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    let settings = Settings {
        workspace_root: root.clone(),
        home: dir.path().join("home"),
        cache_root: Some(dir.path().join("cache")),
        shell: "/bin/bash".into(),
        path: "/usr/bin:/bin".into(),
        lang: "C.UTF-8".into(),
        term: "xterm-256color".into(),
        max_exec_output_bytes: 1024,
        max_job_read_bytes: 1024,
        max_job_log_bytes: 1024,
        upload_max_bytes: 1024 * 1024,
        auto_cleanup_enabled: true,
        cleanup_interval: Duration::from_secs(10),
        job_retention_hours: 168,
        cleanup_batch_size: 1000,
        build_cache_cleanup_enabled: false,
        build_cache_cleanup_interval: Duration::from_secs(3600),
        build_cache_retention: Default::default(),
        sccache_enabled: false,
        sccache_cache_size_gib: 5,
    };
    let workspace = Workspace::new(&root).unwrap();
    workspace.mkdir("projects/fixture", true).unwrap();
    let runtime = ProcessRuntime::new(workspace, settings).unwrap();
    (dir, runtime)
}
