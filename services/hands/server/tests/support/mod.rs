use briareus_server::{process::ProcessRuntime, settings::Settings, workspace::Workspace};
use std::time::Duration;

fn fixture_storage(
    settings: &mut Settings,
    root: &std::path::Path,
    home: &std::path::Path,
    cache: &std::path::Path,
) {
    settings.workspace_root = root.into();
    settings.home = home.into();
    settings.cache_root = Some(cache.into());
    settings.shell = "/bin/bash".into();
    settings.path = "/usr/bin:/bin".into();
    settings.lang = "C.UTF-8".into();
    settings.term = "xterm-256color".into();
}

fn fixture_limits(settings: &mut Settings) {
    settings.max_exec_output_bytes = 1024;
    settings.max_job_read_bytes = 1024;
    settings.max_job_log_bytes = 1024;
    settings.upload_max_bytes = 1024 * 1024;
    settings.auto_cleanup_enabled = true;
    settings.cleanup_interval = Duration::from_secs(10);
    settings.job_retention_hours = 168;
    settings.cleanup_batch_size = 1000;
}

fn fixture_cache_policy(settings: &mut Settings) {
    settings.build_cache_cleanup_enabled = false;
    settings.build_cache_cleanup_interval = Duration::from_secs(3600);
    settings.build_cache_retention = Default::default();
    settings.sccache_enabled = false;
    settings.sccache_cache_size_gib = 5;
}

fn settings(root: &std::path::Path, home: &std::path::Path, cache: &std::path::Path) -> Settings {
    let mut settings = Settings::default();
    fixture_storage(&mut settings, root, home, cache);
    fixture_limits(&mut settings);
    fixture_cache_policy(&mut settings);
    settings
}

pub fn fixture() -> (tempfile::TempDir, ProcessRuntime) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("workspace");
    let settings = settings(&root, &dir.path().join("home"), &dir.path().join("cache"));
    let workspace = Workspace::new(&root).unwrap();
    workspace.mkdir("projects/fixture", true).unwrap();
    let runtime = ProcessRuntime::new(workspace, settings).unwrap();
    (dir, runtime)
}
