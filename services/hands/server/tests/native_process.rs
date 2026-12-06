use briareus_server::{
    jobs::{Jobs, Record, StartRequest},
    process::{ExecRequest, ProcessGroup},
    settings::Policy,
};
use serde_json::{Value, json};
use std::{
    fs,
    future::{Future, poll_fn},
    path::Path,
    task::Poll,
    time::Duration,
};
use tokio::time::{sleep, timeout};

mod support;
use support::fixture;
fn exec(command: &str) -> ExecRequest {
    serde_json::from_value(json!({"workspace_id":"fixture","command":command})).unwrap()
}
fn start(command: &str, interactive: bool) -> StartRequest {
    serde_json::from_value(
        json!({"workspace_id":"fixture","command":command,"interactive":interactive}),
    )
    .unwrap()
}
fn id(value: &Value) -> String {
    value["job_id"].as_str().unwrap().into()
}
fn live(pid: i32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|v| {
            v.rsplit_once(')')
                .map(|(_, tail)| tail.split_whitespace().next().unwrap_or("").to_string())
        })
        .is_some_and(|s| s != "Z")
}
async fn marker(path: &Path) -> i32 {
    timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(value) = fs::read_to_string(path)
                && let Ok(pid) = value.trim().parse()
            {
                return pid;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
async fn assert_gone(pid: i32) {
    timeout(Duration::from_secs(3), async {
        while live(pid) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("child survived process-group cleanup");
}
#[tokio::test]
async fn empty_process_group_finishes_without_a_timer() {
    let (_dir, runtime) = fixture();
    let cwd = runtime.cwd("fixture", "").unwrap();
    let mut child = runtime
        .command("true", &cwd, None)
        .unwrap()
        .spawn()
        .unwrap();
    let group = ProcessGroup::new(&child).unwrap();
    assert!(child.wait().await.unwrap().success());
    let mut finish = std::pin::pin!(group.finish());
    assert!(
        poll_fn(|cx| Poll::Ready(finish.as_mut().poll(cx).is_ready())).await,
        "an empty group must finish on its first poll"
    );
}

#[tokio::test]
async fn exited_leader_still_cleans_term_resistant_descendants() {
    let (_dir, runtime) = fixture();
    let result = timeout(Duration::from_secs(4), runtime.exec(
        exec("mkfifo ready; sh -c 'trap \"\" TERM; echo $$ > stubborn.pid; echo ready > ready; while :; do sleep 1; done' & read -r ready < ready; printf leader-exited"),
        Policy::default(),
    )).await.unwrap().unwrap();
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["stdout"], "leader-exited");
    let child = marker(&runtime.cwd("fixture", "").unwrap().join("stubborn.pid")).await;
    assert_gone(child).await;
}

#[tokio::test]
async fn job_wait_and_read_honor_deadlines_without_poll_quantization() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime).unwrap();
    let id = id(&jobs
        .start(start("sleep 30", false), Policy::default())
        .await
        .unwrap());
    tokio::time::pause();
    let began = tokio::time::Instant::now();
    let waiting = jobs.wait(&id, 0.001).await.unwrap();
    let wait_elapsed = began.elapsed();
    let began = tokio::time::Instant::now();
    let reading = jobs.read(&id, 0, None, 0.001).await.unwrap();
    let read_elapsed = began.elapsed();
    tokio::time::resume();
    jobs.cancel(&id, 0.1).await.unwrap();
    assert_eq!(waiting["state"], "running");
    assert_eq!(reading["state"], "running");
    assert_eq!(reading["output"], "");
    eprintln!("job wait deadline: {wait_elapsed:?}; job read deadline: {read_elapsed:?}");
    assert!(
        wait_elapsed < Duration::from_millis(10),
        "wait overshot deadline: {wait_elapsed:?}"
    );
    assert!(
        read_elapsed < Duration::from_millis(10),
        "read overshot deadline: {read_elapsed:?}"
    );
}

#[tokio::test]
async fn concurrent_job_observers_receive_output_and_completion() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime).unwrap();
    let id = id(&jobs.start(start("stty -echo; printf READY; read -r line; printf 'DATA:%s' \"$line\"; read -r end; printf END", true), Policy::default()).await.unwrap());
    let ready = jobs.read(&id, 0, None, 3.0).await.unwrap();
    assert!(ready["output"].as_str().unwrap().contains("READY"));
    let cursor = ready["next_cursor"].as_u64().unwrap();
    let reader =
        |jobs: Jobs, id: String| async move { jobs.read(&id, cursor, None, 3.0).await.unwrap() };
    let a = tokio::spawn(reader(jobs.clone(), id.clone()));
    let b = tokio::spawn(reader(jobs.clone(), id.clone()));
    let waiter = |jobs: Jobs, id: String| async move { jobs.wait(&id, 3.0).await.unwrap() };
    let cancelled = tokio::spawn(waiter(jobs.clone(), id.clone()));
    let c = tokio::spawn(waiter(jobs.clone(), id.clone()));
    let d = tokio::spawn(waiter(jobs.clone(), id.clone()));
    tokio::task::yield_now().await;
    cancelled.abort();
    jobs.write(&id, "hello\n").unwrap();
    let (a, b) = tokio::join!(a, b);
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a["output"], "DATA:hello");
    assert_eq!(b["output"], "DATA:hello");
    assert_eq!(a["next_cursor"], b["next_cursor"]);
    assert_eq!(jobs.status(&id).unwrap()["state"], "running");
    jobs.write(&id, "done\n").unwrap();
    let (c, d) = tokio::join!(c, d);
    assert_eq!(c.unwrap()["state"], "completed");
    assert_eq!(d.unwrap()["state"], "completed");
    let end = jobs
        .read(&id, a["next_cursor"].as_u64().unwrap(), None, 0.0)
        .await
        .unwrap();
    assert_eq!(end["output"], "END");
    assert_eq!(end["eof"], true);
}

// A descendant outside the owned process group can retain the output pipe.
// The reader deadline must not publish a misleading complete log or leave
// a writer running after the terminal record becomes visible.
#[tokio::test]
async fn incomplete_drain_publishes_stable_truncated_eof() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime).unwrap();
    let id = id(&jobs
        .start(
            start(
                "mkfifo ready; setsid sh -c 'printf READY; echo ready > ready; sleep 3; printf LATE' & read -r ready < ready; printf LEADER",
                false,
            ),
            Policy::default(),
        )
        .await
        .unwrap());
    let completed = jobs.wait(&id, 5.0).await.unwrap();
    assert_eq!(completed["state"], "completed");
    assert_eq!(completed["output_truncated"], true);
    let output = jobs.read(&id, 0, None, 0.0).await.unwrap();
    assert_eq!(output["output"], "READYLEADER");
    assert_eq!(output["eof"], true);
    assert_eq!(output["output_truncated"], true);
    assert_eq!(
        jobs.read(&id, output["next_cursor"].as_u64().unwrap(), None, 0.0)
            .await
            .unwrap()["output"],
        ""
    );
}

#[tokio::test]
#[ignore = "manual isolated latency sample"]
async fn short_exec_latency_sample() {
    let (_dir, runtime) = fixture();
    let mut samples = Vec::new();
    for _ in 0..21 {
        let start = std::time::Instant::now();
        let value = runtime.exec(exec("true"), Policy::default()).await.unwrap();
        assert_eq!(value["exit_code"], 0);
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(f64::total_cmp);
    eprintln!(
        "short exec latency (21 samples, ms): min={:.3} median={:.3} max={:.3}",
        samples[0], samples[10], samples[20]
    );
}

#[tokio::test]
async fn bounded_exec_and_inherited_stdout() {
    let (_dir, runtime) = fixture();
    let value = timeout(
        Duration::from_secs(4),
        runtime.exec(exec("sleep 30 & echo finished"), Policy::default()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(value["stdout"], "finished\n");
    assert_eq!(value["timed_out"], false);
    let value = runtime
        .exec(
            exec("printf '%02048d' 0; printf '%02048d' 0 >&2"),
            Policy::default(),
        )
        .await
        .unwrap();
    assert_eq!(value["stdout"].as_str().unwrap().len(), 1024);
    assert_eq!(value["stderr"].as_str().unwrap().len(), 1024);
    assert_eq!(value["stdout_truncated"], true);
    assert_eq!(value["stderr_truncated"], true);
    let mut request = exec("sleep 30");
    request.timeout_seconds = 0.1;
    let value = runtime.exec(request, Policy::default()).await.unwrap();
    assert_eq!(value["timed_out"], true);
}
#[tokio::test]
async fn cancelled_exec_kills_group_and_releases_slot() {
    let (_dir, runtime) = fixture();
    let policy = Policy {
        max_concurrent_processes: 1,
        ..Policy::default()
    };
    let worker = runtime.clone();
    let task = tokio::spawn(async move {
        worker
            .exec(
                exec(
                    "sh -c 'trap \"\" TERM; echo $$ > child.pid; while :; do sleep 1; done' & wait",
                ),
                policy,
            )
            .await
    });
    let child = marker(&runtime.cwd("fixture", "").unwrap().join("child.pid")).await;
    assert!(live(child));
    assert!(runtime.exec(exec("echo rejected"), policy).await.is_err());
    task.abort();
    assert_gone(child).await;
    timeout(Duration::from_secs(3), async {
        loop {
            if runtime.exec(exec("echo admitted"), policy).await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn jobs_cancel_limit_and_cursor() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime.clone()).unwrap();
    let policy = Policy {
        max_concurrent_processes: 1,
        ..Policy::default()
    };
    let job = jobs
        .start(
            start(
                "sh -c 'trap \"\" TERM; echo $$ > child.pid; while :; do sleep 1; done' & wait",
                false,
            ),
            policy,
        )
        .await
        .unwrap();
    let child = marker(&runtime.cwd("fixture", "").unwrap().join("child.pid")).await;
    let id1 = id(&job);
    assert!(jobs.delete(&id1, "test").is_err());
    assert!(runtime.exec(exec("echo rejected"), policy).await.is_err());
    assert!(
        jobs.start(start("echo rejected", false), policy)
            .await
            .is_err()
    );
    assert_eq!(jobs.cancel(&id1, 0.1).await.unwrap()["state"], "cancelled");
    assert_gone(child).await;
    let id2 = id(&jobs
        .start(
            start("printf abc; printf def >&2; sleep 30 &", false),
            policy,
        )
        .await
        .unwrap());
    assert_eq!(jobs.wait(&id2, 3.0).await.unwrap()["state"], "completed");
    let value = jobs.read(&id2, 0, Some(3), 0.0).await.unwrap();
    assert_eq!(value["output"], "abc");
    assert_eq!(value["next_cursor"], 3);
    assert_eq!(
        jobs.read(&id2, 3, None, 0.0).await.unwrap()["output"],
        "def"
    );
    assert!(jobs.read(&id2, 10, None, 0.0).await.is_err());
    let id3 = id(&jobs
        .start(start("printf '%02048d' 0", false), policy)
        .await
        .unwrap());
    assert_eq!(
        jobs.wait(&id3, 3.0).await.unwrap()["output_truncated"],
        true
    );
    assert_eq!(
        jobs.read(&id3, 0, None, 0.0).await.unwrap()["total_output_bytes"],
        1024
    );
}
#[tokio::test]
async fn pty_roundtrip_and_resize() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime).unwrap();
    let id = id(&jobs
        .start(
            start(
                "stty -echo; printf READY; read -r line; stty size; printf 'received:%s' \"$line\"",
                true,
            ),
            Policy::default(),
        )
        .await
        .unwrap());
    let output = jobs.read(&id, 0, None, 3.0).await.unwrap();
    assert!(output["output"].as_str().unwrap().contains("READY"));
    jobs.resize(&id, 90, 35).unwrap();
    jobs.write(&id, "hello\n").unwrap();
    assert_eq!(jobs.wait(&id, 3.0).await.unwrap()["state"], "completed");
    let output = jobs.read(&id, 0, None, 0.0).await.unwrap();
    let output = output["output"].as_str().unwrap();
    assert!(output.contains("35 90"), "{output}");
    assert!(output.contains("received:hello"), "{output}");
}
#[tokio::test]
async fn legacy_metadata_recovery_and_retention() {
    let (_dir, runtime) = fixture();
    let root = runtime.settings.home.join(".terminal/jobs");
    let old = "11111111111111111111111111111111";
    let interrupted = "22222222222222222222222222222222";
    for (id, state, ended) in [
        (old, "completed", Some(1000.0)),
        (interrupted, "running", None),
    ] {
        let path = root.join(id);
        fs::create_dir_all(&path).unwrap();
        let log = path.join("output.log");
        fs::write(&log, b"legacy log").unwrap();
        fs::write(path.join("metadata.json"),serde_json::to_vec(&json!({
            "job_id":id,"workspace_id":"fixture","command":"echo legacy","cwd":"/workspace/projects/fixture",
            "interactive":false,"label":"","state":state,"created_at":1000.0,"started_at":1000.0,
            "ended_at":ended,"exit_code":null,"signal_number":null,"pid":1234567,
            "log_path":log,"log_truncated":false,"timeout_seconds":60
        })).unwrap()).unwrap();
    }
    let jobs = Jobs::open(runtime.clone()).unwrap();
    assert_eq!(jobs.status(interrupted).unwrap()["state"], "interrupted");
    assert_eq!(jobs.status(interrupted).unwrap()["pid"], Value::Null);
    assert_eq!(
        jobs.read(old, 0, None, 0.0).await.unwrap()["output"],
        "legacy log"
    );
    let persisted: Record =
        serde_json::from_slice(&fs::read(root.join(interrupted).join("metadata.json")).unwrap())
            .unwrap();
    assert_eq!(persisted.state, "interrupted");
    assert_eq!(
        jobs.cleanup(168, true, 100).unwrap()["job_ids"],
        json!([old])
    );
    assert!(root.join(old).exists());
    jobs.cleanup(168, false, 100).unwrap();
    assert!(!root.join(old).exists());
    assert!(root.join(interrupted).exists());
    assert!(runtime.workspace.project_path("fixture").unwrap().exists());
}

#[tokio::test]
async fn shared_mount_environment_and_workspace_lifecycle() {
    let (dir, runtime) = fixture();
    let jobs = Jobs::open(runtime.clone()).unwrap();
    let workspace = &runtime.workspace;
    workspace
        .mkdir("toolchains/platformio/packages", true)
        .unwrap();
    workspace
        .mkdir("toolchains/platformio/platforms", true)
        .unwrap();
    let mut request = exec(
        "printf '%s\\n' \"$HOME\" \"$UV_CACHE_DIR\" \"$GOMODCACHE\" \"$PLATFORMIO_PACKAGES_DIR\" \"$PLATFORMIO_PLATFORMS_DIR\"; printf created > source.txt",
    );
    request.env = Some(std::collections::BTreeMap::from([(
        "UV_CACHE_DIR".into(),
        dir.path().join("override").display().to_string(),
    )]));
    let result = runtime.exec(request, Policy::default()).await.unwrap();
    let lines: Vec<_> = result["stdout"]
        .as_str()
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        lines,
        [
            runtime.settings.home.display().to_string(),
            dir.path().join("override").display().to_string(),
            runtime
                .settings
                .cache_root
                .as_ref()
                .unwrap()
                .join("go-mod")
                .display()
                .to_string(),
            workspace
                .root()
                .join("toolchains/platformio/packages")
                .display()
                .to_string(),
            workspace
                .root()
                .join("toolchains/platformio/platforms")
                .display()
                .to_string()
        ]
    );
    assert_eq!(
        workspace
            .read("projects/fixture/source.txt", 0, 20)
            .unwrap()["data_base64"],
        "Y3JlYXRlZA=="
    );
    workspace
        .write_text("browser/downloads/example", "downloaded", false, true)
        .unwrap();
    workspace
        .transfer(
            "browser/downloads/example",
            "projects/fixture/download.txt",
            false,
            true,
        )
        .unwrap();
    assert_eq!(
        runtime
            .exec(exec("cat download.txt"), Policy::default())
            .await
            .unwrap()["stdout"],
        "downloaded"
    );
    assert_eq!(jobs.workspace_create("other").unwrap()["created"], true);
    assert_eq!(jobs.workspace_create("other").unwrap()["created"], false);
    let active = id(&jobs
        .start(start("sleep 30", false), Policy::default())
        .await
        .unwrap());
    assert!(jobs.workspace_delete("fixture", false).await.is_err());
    assert_eq!(
        jobs.workspace_delete("fixture", true).await.unwrap()["deleted"],
        true
    );
    assert_eq!(jobs.status(&active).unwrap()["state"], "cancelled");
    assert!(workspace.project_path("other").unwrap().exists());
    assert!(!workspace.project_path("fixture").unwrap().exists());
}

#[test]
fn managed_jvm_and_native_environment_keeps_project_overrides() {
    let (dir, runtime) = fixture();
    let tools = runtime.workspace.root().join("toolchains");
    std::fs::create_dir_all(tools.join("jdk21/bin")).unwrap();
    std::fs::write(tools.join("jdk21/bin/java"), "#!/bin/sh\n").unwrap();
    std::fs::write(tools.join("jdk21/bin/javac"), "#!/bin/sh\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        tools.join("jdk21/bin/java"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::set_permissions(
        tools.join("jdk21/bin/javac"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    // Android support must not invent an installed SDK.
    std::fs::create_dir_all(tools.join("android-sdk")).unwrap();
    let env = runtime.environment(None).unwrap();
    assert_eq!(
        env.get("GRADLE_USER_HOME"),
        Some(&runtime.settings.home.join(".gradle").display().to_string())
    );
    assert_eq!(
        env.get("JAVA_HOME"),
        Some(&tools.join("jdk21").display().to_string())
    );
    assert!(!env.contains_key("ANDROID_HOME"));
    std::fs::create_dir_all(tools.join("android-sdk/platform-tools")).unwrap();
    std::fs::create_dir_all(tools.join("android-sdk/platforms")).unwrap();
    std::fs::write(tools.join("android-sdk/platform-tools/adb"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(
        tools.join("android-sdk/platform-tools/adb"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let env = runtime.environment(None).unwrap();
    assert_eq!(
        env.get("ANDROID_HOME"),
        Some(&tools.join("android-sdk").display().to_string())
    );
    let custom = dir.path().join("custom").display().to_string();
    let env = runtime
        .environment(Some(std::collections::BTreeMap::from([
            ("JAVA_HOME".into(), custom.clone()),
            ("GRADLE_USER_HOME".into(), custom.clone()),
            ("ANDROID_SDK_ROOT".into(), custom.clone()),
            ("CMAKE_C_COMPILER_LAUNCHER".into(), String::new()),
        ])))
        .unwrap();
    assert_eq!(env["JAVA_HOME"], custom);
    assert_eq!(env["GRADLE_USER_HOME"], custom);
    assert_eq!(env["ANDROID_SDK_ROOT"], custom);
    assert!(!env.contains_key("ANDROID_HOME"));
    assert_eq!(env["CMAKE_C_COMPILER_LAUNCHER"], "");
}

#[test]
fn compiler_launcher_defaults_require_real_ccache_and_preserve_explicit_values() {
    let (dir, mut runtime) = fixture();
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let settings = std::sync::Arc::get_mut(&mut runtime.settings).unwrap();
    settings.path = bin.display().to_string();
    let env = runtime.environment(None).unwrap();
    assert!(!env.contains_key("CMAKE_C_COMPILER_LAUNCHER"));
    std::fs::write(bin.join("ccache"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(bin.join("ccache"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = runtime.environment(None).unwrap();
    assert_eq!(
        env.get("CMAKE_C_COMPILER_LAUNCHER").map(String::as_str),
        Some("ccache")
    );
    assert_eq!(
        env.get("CMAKE_CXX_COMPILER_LAUNCHER").map(String::as_str),
        Some("ccache")
    );
    let env = runtime
        .environment(Some(std::collections::BTreeMap::from([
            ("CMAKE_C_COMPILER_LAUNCHER".into(), "custom-launcher".into()),
            ("CMAKE_CXX_COMPILER_LAUNCHER".into(), String::new()),
        ])))
        .unwrap();
    assert_eq!(env["CMAKE_C_COMPILER_LAUNCHER"], "custom-launcher");
    assert_eq!(env["CMAKE_CXX_COMPILER_LAUNCHER"], "");
}

#[test]
fn rust_compiler_cache_defaults_preserve_explicit_config() {
    let (_dir, mut runtime) = fixture();
    assert!(
        !runtime
            .environment(None)
            .unwrap()
            .contains_key("SCCACHE_SERVER_UDS")
    );
    std::sync::Arc::get_mut(&mut runtime.settings)
        .unwrap()
        .sccache_enabled = true;
    let env = runtime.environment(None).unwrap();
    assert_eq!(env["BRIAREUS_SERVER_SCCACHE_MANAGED"], "1");
    assert_eq!(env["SCCACHE_CONF"], "/dev/null");
    assert_eq!(env["SCCACHE_CLIENT_SIDE"], "1");
    assert_eq!(env["SCCACHE_CACHE_SIZE"], "5G");
    assert_eq!(
        env["SCCACHE_SERVER_UDS"],
        runtime
            .settings
            .cache_root
            .as_ref()
            .unwrap()
            .join(".sccache.sock")
            .display()
            .to_string()
    );
    for (key, value) in [
        ("SCCACHE_CONF", "/custom/config"),
        ("SCCACHE_DIR", "/custom/cache"),
        ("SCCACHE_SERVER_PORT", "4228"),
        ("TERMINAL_SCCACHE_ENABLED", "false"),
    ] {
        let env = runtime
            .environment(Some(std::collections::BTreeMap::from([(
                key.into(),
                value.into(),
            )])))
            .unwrap();
        assert_eq!(env[key], value);
        assert!(!env.contains_key("BRIAREUS_SERVER_SCCACHE_MANAGED"));
        assert!(!env.contains_key("SCCACHE_SERVER_UDS"));
    }
    let conf = runtime.settings.home.join(".config/sccache");
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::write(conf.join("config"), "").unwrap();
    assert!(
        !runtime
            .environment(None)
            .unwrap()
            .contains_key("BRIAREUS_SERVER_SCCACHE_MANAGED")
    );
}
