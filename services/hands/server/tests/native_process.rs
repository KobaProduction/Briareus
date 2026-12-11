use briareus_server::workspace::{FileWriteOptions, TransferOptions};
use briareus_server::{
    jobs::{Jobs, Record, StartRequest},
    process::{ExecRequest, ProcessGroup, ProcessRuntime},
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

async fn observe_short_deadlines(jobs: &Jobs, job_id: &str) -> (Value, Value, Duration, Duration) {
    tokio::time::pause();
    let began = tokio::time::Instant::now();
    let waiting = jobs.wait(job_id, 0.001).await.unwrap();
    let wait_elapsed = began.elapsed();
    let began = tokio::time::Instant::now();
    let reading = jobs.read(job_id, 0, None, 0.001).await.unwrap();
    let read_elapsed = began.elapsed();
    tokio::time::resume();
    (waiting, reading, wait_elapsed, read_elapsed)
}

fn assert_short_deadlines(waiting: Value, reading: Value, wait: Duration, read: Duration) {
    assert_eq!(waiting["state"], "running");
    assert_eq!(reading["state"], "running");
    assert_eq!(reading["output"], "");
    eprintln!("job wait deadline: {wait:?}; job read deadline: {read:?}");
    assert!(
        wait < Duration::from_millis(10),
        "wait overshot deadline: {wait:?}"
    );
    assert!(
        read < Duration::from_millis(10),
        "read overshot deadline: {read:?}"
    );
}

#[tokio::test]
async fn job_wait_and_read_honor_deadlines_without_poll_quantization() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime).unwrap();
    let job_id = id(&jobs
        .start(start("sleep 30", false), Policy::default())
        .await
        .unwrap());
    let (waiting, reading, wait, read) = observe_short_deadlines(&jobs, &job_id).await;
    jobs.cancel(&job_id, 0.1).await.unwrap();
    assert_short_deadlines(waiting, reading, wait, read);
}

type ValueTask = tokio::task::JoinHandle<Value>;

async fn start_observed_job(jobs: &Jobs) -> (String, u64) {
    let job_id = id(&jobs.start(start(
        "stty -echo; printf READY; read -r line; printf 'DATA:%s' \"$line\"; read -r end; printf END",
        true,
    ), Policy::default()).await.unwrap());
    let ready = jobs.read(&job_id, 0, None, 3.0).await.unwrap();
    assert!(ready["output"].as_str().unwrap().contains("READY"));
    (job_id, ready["next_cursor"].as_u64().unwrap())
}

fn output_observers(jobs: &Jobs, job_id: &str, cursor: u64) -> (ValueTask, ValueTask) {
    let reader =
        |jobs: Jobs, id: String| async move { jobs.read(&id, cursor, None, 3.0).await.unwrap() };
    (
        tokio::spawn(reader(jobs.clone(), job_id.to_owned())),
        tokio::spawn(reader(jobs.clone(), job_id.to_owned())),
    )
}

fn completion_observers(jobs: &Jobs, job_id: &str) -> (ValueTask, ValueTask, ValueTask) {
    let waiter = |jobs: Jobs, id: String| async move { jobs.wait(&id, 3.0).await.unwrap() };
    (
        tokio::spawn(waiter(jobs.clone(), job_id.to_owned())),
        tokio::spawn(waiter(jobs.clone(), job_id.to_owned())),
        tokio::spawn(waiter(jobs.clone(), job_id.to_owned())),
    )
}

async fn assert_both_readers(a: ValueTask, b: ValueTask) -> u64 {
    let (a, b) = tokio::join!(a, b);
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a["output"], "DATA:hello");
    assert_eq!(b["output"], "DATA:hello");
    assert_eq!(a["next_cursor"], b["next_cursor"]);
    a["next_cursor"].as_u64().unwrap()
}

async fn assert_both_completions(c: ValueTask, d: ValueTask) {
    let (c, d) = tokio::join!(c, d);
    assert_eq!(c.unwrap()["state"], "completed");
    assert_eq!(d.unwrap()["state"], "completed");
}

async fn assert_observed_tail(jobs: &Jobs, job_id: &str, cursor: u64) {
    let end = jobs.read(job_id, cursor, None, 0.0).await.unwrap();
    assert_eq!(end["output"], "END");
    assert_eq!(end["eof"], true);
}

#[tokio::test]
async fn concurrent_job_observers_receive_output_and_completion() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime).unwrap();
    let (job_id, cursor) = start_observed_job(&jobs).await;
    let (a, b) = output_observers(&jobs, &job_id, cursor);
    let (cancelled, c, d) = completion_observers(&jobs, &job_id);
    tokio::task::yield_now().await;
    cancelled.abort();
    jobs.write(&job_id, "hello\n").unwrap();
    let next = assert_both_readers(a, b).await;
    assert_eq!(jobs.status(&job_id).unwrap()["state"], "running");
    jobs.write(&job_id, "done\n").unwrap();
    assert_both_completions(c, d).await;
    assert_observed_tail(&jobs, &job_id, next).await;
}

async fn start_unfinished_output(jobs: &Jobs) -> String {
    id(&jobs.start(start(
        "mkfifo ready; setsid sh -c 'printf READY; echo ready > ready; sleep 3; printf LATE' & read -r ready < ready; printf LEADER",
        false,
    ), Policy::default()).await.unwrap())
}

async fn assert_truncated_eof(jobs: &Jobs, job_id: &str) {
    let completed = jobs.wait(job_id, 5.0).await.unwrap();
    assert_eq!(completed["state"], "completed");
    assert_eq!(completed["output_truncated"], true);
    let output = jobs.read(job_id, 0, None, 0.0).await.unwrap();
    assert_eq!(output["output"], "READYLEADER");
    assert_eq!(output["eof"], true);
    assert_eq!(output["output_truncated"], true);
    assert_eq!(
        jobs.read(job_id, output["next_cursor"].as_u64().unwrap(), None, 0.0)
            .await
            .unwrap()["output"],
        ""
    );
}

#[tokio::test]
async fn incomplete_drain_publishes_stable_truncated_eof() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime).unwrap();
    let job_id = start_unfinished_output(&jobs).await;
    assert_truncated_eof(&jobs, &job_id).await;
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

async fn assert_inherited_stdout(runtime: &ProcessRuntime) {
    let value = timeout(
        Duration::from_secs(4),
        runtime.exec(exec("sleep 30 & echo finished"), Policy::default()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(value["stdout"], "finished\n");
    assert_eq!(value["timed_out"], false);
}

async fn assert_bounded_streams(runtime: &ProcessRuntime) {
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
}

async fn assert_exec_timeout(runtime: &ProcessRuntime) {
    let mut request = exec("sleep 30");
    request.timeout_seconds = 0.1;
    let value = runtime.exec(request, Policy::default()).await.unwrap();
    assert_eq!(value["timed_out"], true);
}

#[tokio::test]
async fn bounded_exec_and_inherited_stdout() {
    let (_dir, runtime) = fixture();
    assert_inherited_stdout(&runtime).await;
    assert_bounded_streams(&runtime).await;
    assert_exec_timeout(&runtime).await;
}
fn single_process_policy() -> Policy {
    Policy {
        max_concurrent_processes: 1,
        ..Policy::default()
    }
}

fn start_cancelled_exec(
    runtime: &ProcessRuntime,
    policy: Policy,
) -> tokio::task::JoinHandle<anyhow::Result<Value>> {
    let worker = runtime.clone();
    tokio::spawn(async move {
        worker
            .exec(
                exec(
                    "sh -c 'trap \"\" TERM; echo $$ > child.pid; while :; do sleep 1; done' & wait",
                ),
                policy,
            )
            .await
    })
}

async fn wait_for_released_slot(runtime: &ProcessRuntime, policy: Policy) {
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
async fn cancelled_exec_kills_group_and_releases_slot() {
    let (_dir, runtime) = fixture();
    let policy = single_process_policy();
    let task = start_cancelled_exec(&runtime, policy);
    let child = marker(&runtime.cwd("fixture", "").unwrap().join("child.pid")).await;
    assert!(live(child));
    assert!(runtime.exec(exec("echo rejected"), policy).await.is_err());
    task.abort();
    assert_gone(child).await;
    wait_for_released_slot(&runtime, policy).await;
}
async fn start_held_job(jobs: &Jobs, policy: Policy) -> String {
    id(&jobs
        .start(
            start(
                "sh -c 'trap \"\" TERM; echo $$ > child.pid; while :; do sleep 1; done' & wait",
                false,
            ),
            policy,
        )
        .await
        .unwrap())
}

async fn check_concurrent_job_limit(
    jobs: &Jobs,
    runtime: &ProcessRuntime,
    policy: Policy,
    job_id: &str,
) {
    assert!(jobs.delete(job_id, "test").is_err());
    assert!(runtime.exec(exec("echo rejected"), policy).await.is_err());
    assert!(
        jobs.start(start("echo rejected", false), policy)
            .await
            .is_err()
    );
    assert_eq!(
        jobs.cancel(job_id, 0.1).await.unwrap()["state"],
        "cancelled"
    );
}

async fn check_two_stream_cursors(jobs: &Jobs, policy: Policy) {
    let second = id(&jobs
        .start(
            start("printf abc; printf def >&2; sleep 30 &", false),
            policy,
        )
        .await
        .unwrap());
    assert_eq!(jobs.wait(&second, 3.0).await.unwrap()["state"], "completed");
    let value = jobs.read(&second, 0, Some(3), 0.0).await.unwrap();
    assert_eq!(value["output"], "abc");
    assert_eq!(value["next_cursor"], 3);
    assert_eq!(
        jobs.read(&second, 3, None, 0.0).await.unwrap()["output"],
        "def"
    );
    assert!(jobs.read(&second, 10, None, 0.0).await.is_err());
}

async fn check_bounded_job_log(jobs: &Jobs, policy: Policy) {
    let third = id(&jobs
        .start(start("printf '%02048d' 0", false), policy)
        .await
        .unwrap());
    assert_eq!(
        jobs.wait(&third, 3.0).await.unwrap()["output_truncated"],
        true
    );
    assert_eq!(
        jobs.read(&third, 0, None, 0.0).await.unwrap()["total_output_bytes"],
        1024
    );
}

#[tokio::test]
async fn jobs_cancel_limit_and_cursor() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime.clone()).unwrap();
    let policy = single_process_policy();
    let job_id = start_held_job(&jobs, policy).await;
    let child = marker(&runtime.cwd("fixture", "").unwrap().join("child.pid")).await;
    check_concurrent_job_limit(&jobs, &runtime, policy, &job_id).await;
    assert_gone(child).await;
    check_two_stream_cursors(&jobs, policy).await;
    check_bounded_job_log(&jobs, policy).await;
}
async fn start_terminal_roundtrip(jobs: &Jobs) -> String {
    id(&jobs
        .start(
            start(
                "stty -echo; printf READY; read -r line; stty size; printf 'received:%s' \"$line\"",
                true,
            ),
            Policy::default(),
        )
        .await
        .unwrap())
}

async fn check_terminal_roundtrip(jobs: &Jobs, job_id: &str) {
    let output = jobs.read(job_id, 0, None, 3.0).await.unwrap();
    assert!(output["output"].as_str().unwrap().contains("READY"));
    jobs.resize(job_id, 90, 35).unwrap();
    jobs.write(job_id, "hello\n").unwrap();
    assert_eq!(jobs.wait(job_id, 3.0).await.unwrap()["state"], "completed");
    let output = jobs.read(job_id, 0, None, 0.0).await.unwrap();
    let output = output["output"].as_str().unwrap();
    assert!(output.contains("35 90"), "{output}");
    assert!(output.contains("received:hello"), "{output}");
}

#[tokio::test]
async fn pty_roundtrip_and_resize() {
    let (_dir, runtime) = fixture();
    let jobs = Jobs::open(runtime).unwrap();
    let job_id = start_terminal_roundtrip(&jobs).await;
    check_terminal_roundtrip(&jobs, &job_id).await;
}
fn write_legacy_job(root: &Path, job_id: &str, state: &str, ended: Option<f64>) {
    let path = root.join(job_id);
    fs::create_dir_all(&path).unwrap();
    let log = path.join("output.log");
    fs::write(&log, b"legacy log").unwrap();
    let record = json!({
        "job_id":job_id,"workspace_id":"fixture","command":"echo legacy",
        "cwd":"/workspace/projects/fixture","interactive":false,
        "label":"","state":state,"created_at":1000.0,"started_at":1000.0,
        "ended_at":ended,"exit_code":null,"signal_number":null,
        "pid":1234567,"log_path":log,"log_truncated":false,"timeout_seconds":60
    });
    fs::write(
        path.join("metadata.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}

async fn assert_recovered_jobs(jobs: &Jobs, root: &Path, old: &str, interrupted: &str) {
    assert_eq!(jobs.status(interrupted).unwrap()["state"], "interrupted");
    assert_eq!(jobs.status(interrupted).unwrap()["pid"], Value::Null);
    assert_eq!(
        jobs.read(old, 0, None, 0.0).await.unwrap()["output"],
        "legacy log"
    );
    let stored: Record =
        serde_json::from_slice(&fs::read(root.join(interrupted).join("metadata.json")).unwrap())
            .unwrap();
    assert_eq!(stored.state, "interrupted");
}

fn assert_retained_jobs(jobs: &Jobs, root: &Path, old: &str, interrupted: &str) {
    assert_eq!(
        jobs.cleanup(168, true, 100).unwrap()["job_ids"],
        json!([old])
    );
    assert!(root.join(old).exists());
    jobs.cleanup(168, false, 100).unwrap();
    assert!(!root.join(old).exists());
    assert!(root.join(interrupted).exists());
}

#[tokio::test]
async fn legacy_metadata_recovery_and_retention() {
    let (_dir, runtime) = fixture();
    let root = runtime.settings.home.join(".terminal/jobs");
    let old = "11111111111111111111111111111111";
    let interrupted = "22222222222222222222222222222222";
    write_legacy_job(&root, old, "completed", Some(1000.0));
    write_legacy_job(&root, interrupted, "running", None);
    let jobs = Jobs::open(runtime.clone()).unwrap();
    assert_recovered_jobs(&jobs, &root, old, interrupted).await;
    assert_retained_jobs(&jobs, &root, old, interrupted);
    assert!(runtime.workspace.project_path("fixture").unwrap().exists());
}

fn create_platformio_tree(runtime: &ProcessRuntime) {
    for subdir in [
        "toolchains/platformio/packages",
        "toolchains/platformio/platforms",
    ] {
        runtime.workspace.mkdir(subdir, true).unwrap();
    }
}

fn mount_path(runtime: &ProcessRuntime, subpath: &str) -> String {
    runtime.workspace.root().join(subpath).display().to_string()
}

fn override_probe(override_dir: &Path) -> ExecRequest {
    let mut request = exec(
        "printf '%s\n' \"$HOME\" \"$UV_CACHE_DIR\" \"$GOMODCACHE\" \"$PLATFORMIO_PACKAGES_DIR\" \"$PLATFORMIO_PLATFORMS_DIR\"; printf created > source.txt",
    );
    request.env = Some(std::collections::BTreeMap::from([(
        "UV_CACHE_DIR".into(),
        override_dir.display().to_string(),
    )]));
    request
}

fn expected_mount_environment(runtime: &ProcessRuntime, override_dir: &Path) -> Vec<String> {
    vec![
        runtime.settings.home.display().to_string(),
        override_dir.display().to_string(),
        runtime
            .settings
            .cache_root
            .as_ref()
            .unwrap()
            .join("go-mod")
            .display()
            .to_string(),
        mount_path(runtime, "toolchains/platformio/packages"),
        mount_path(runtime, "toolchains/platformio/platforms"),
    ]
}

async fn assert_mount_environment(runtime: &ProcessRuntime, override_dir: &Path) {
    let result = runtime
        .exec(override_probe(override_dir), Policy::default())
        .await
        .unwrap();
    let lines: Vec<String> = result["stdout"]
        .as_str()
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines, expected_mount_environment(runtime, override_dir));
    assert_eq!(
        runtime
            .workspace
            .read("projects/fixture/source.txt", 0, 20)
            .unwrap()["data_base64"],
        "Y3JlYXRlZA=="
    );
}

fn move_browser_download(runtime: &ProcessRuntime) {
    let workspace = &runtime.workspace;
    workspace
        .write_text(
            "browser/downloads/example",
            "downloaded",
            FileWriteOptions::create_new(true),
        )
        .unwrap();
    workspace
        .transfer(
            "browser/downloads/example",
            "projects/fixture/download.txt",
            TransferOptions::relocate(false),
        )
        .unwrap();
}

async fn assert_shared_file_transfer(runtime: &ProcessRuntime) {
    move_browser_download(runtime);
    assert_eq!(
        runtime
            .exec(exec("cat download.txt"), Policy::default())
            .await
            .unwrap()["stdout"],
        "downloaded"
    );
}

async fn assert_workspace_lifecycle(jobs: &Jobs, runtime: &ProcessRuntime) {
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
    assert!(runtime.workspace.project_path("other").unwrap().exists());
    assert!(!runtime.workspace.project_path("fixture").unwrap().exists());
}

#[tokio::test]
async fn shared_mount_environment_and_workspace_lifecycle() {
    let (dir, runtime) = fixture();
    let jobs = Jobs::open(runtime.clone()).unwrap();
    create_platformio_tree(&runtime);
    assert_mount_environment(&runtime, &dir.path().join("override")).await;
    assert_shared_file_transfer(&runtime).await;
    assert_workspace_lifecycle(&jobs, &runtime).await;
}

fn create_jdk21(toolchains: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(toolchains.join("jdk21/bin")).unwrap();
    for name in ["java", "javac"] {
        let path = toolchains.join("jdk21/bin").join(name);
        fs::write(&path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn assert_jvm_defaults(runtime: &ProcessRuntime, tools: &Path) {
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
}

fn assert_android_sdk_discovery(runtime: &ProcessRuntime, tools: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let sdk = tools.join("android-sdk");
    fs::create_dir_all(sdk.join("platform-tools")).unwrap();
    fs::create_dir_all(sdk.join("platforms")).unwrap();
    let adb = sdk.join("platform-tools/adb");
    fs::write(&adb, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&adb, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        runtime.environment(None).unwrap().get("ANDROID_HOME"),
        Some(&sdk.display().to_string())
    );
}

fn assert_java_environment_override(runtime: &ProcessRuntime, custom: String) {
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
fn managed_jvm_and_native_environment_keeps_project_overrides() {
    let (dir, runtime) = fixture();
    let tools = runtime.workspace.root().join("toolchains");
    create_jdk21(&tools);
    // An SDK root alone is not evidence that Android is actually installed.
    fs::create_dir_all(tools.join("android-sdk")).unwrap();
    assert_jvm_defaults(&runtime, &tools);
    assert_android_sdk_discovery(&runtime, &tools);
    let custom = dir.path().join("custom").display().to_string();
    assert_java_environment_override(&runtime, custom);
}

fn install_ccache(bin: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(bin.join("ccache"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(bin.join("ccache"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn assert_native_ccache_defaults(runtime: &ProcessRuntime) {
    let env = runtime.environment(None).unwrap();
    assert_eq!(
        env.get("CMAKE_C_COMPILER_LAUNCHER").map(String::as_str),
        Some("ccache")
    );
    assert_eq!(
        env.get("CMAKE_CXX_COMPILER_LAUNCHER").map(String::as_str),
        Some("ccache")
    );
}

fn assert_explicit_ccache_launchers(runtime: &ProcessRuntime) {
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
fn compiler_launcher_defaults_require_real_ccache_and_preserve_explicit_values() {
    let (dir, mut runtime) = fixture();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    std::sync::Arc::get_mut(&mut runtime.settings).unwrap().path = bin.display().to_string();
    assert!(
        !runtime
            .environment(None)
            .unwrap()
            .contains_key("CMAKE_C_COMPILER_LAUNCHER")
    );
    install_ccache(&bin);
    assert_native_ccache_defaults(&runtime);
    assert_explicit_ccache_launchers(&runtime);
}

fn assert_sccache_defaults(runtime: &ProcessRuntime) {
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
}

fn assert_sccache_overrides(runtime: &ProcessRuntime) {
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
}

fn assert_local_sccache_config_disables_managed(runtime: &ProcessRuntime) {
    let conf = runtime.settings.home.join(".config/sccache");
    fs::create_dir_all(&conf).unwrap();
    fs::write(conf.join("config"), "").unwrap();
    assert!(
        !runtime
            .environment(None)
            .unwrap()
            .contains_key("BRIAREUS_SERVER_SCCACHE_MANAGED")
    );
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
    assert_sccache_defaults(&runtime);
    assert_sccache_overrides(&runtime);
    assert_local_sccache_config_disables_managed(&runtime);
}
