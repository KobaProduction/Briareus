mod support;
use briareus_server::{
    git_push::{self, PushRequest},
    terminal::PolicyClient,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use support::fixture;
fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
fn write_exec(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
fn hash(path: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}
#[tokio::test]
async fn real_push_preserves_hooks_and_checks_binding() {
    let (dir, mut runtime) = fixture();
    // Give the isolated fixture a known executable toolchain without touching
    // the real Server's Git configuration, credentials or remote.
    let tools = dir.path().join("tools");
    fs::create_dir(&tools).unwrap();
    write_exec(
        &tools.join("project-quality"),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > quality-argv\ncat > quality-stdin\n",
    );
    std::sync::Arc::get_mut(&mut runtime.settings).unwrap().path =
        format!("{}:/usr/bin:/bin", tools.display());
    let bare = dir.path().join("remote.git");
    git(
        dir.path(),
        &[
            "init",
            "--bare",
            "--initial-branch=main",
            bare.to_str().unwrap(),
        ],
    );
    let project = runtime.cwd("fixture", "").unwrap();
    git(&project, &["init", "--initial-branch=main"]);
    git(&project, &["config", "user.name", "Fixture"]);
    git(&project, &["config", "user.email", "fixture@example.test"]);
    fs::write(project.join("source"), "one").unwrap();
    git(&project, &["add", "source"]);
    git(&project, &["commit", "-m", "fixture"]);
    let remote = url::Url::from_file_path(&bare).unwrap().to_string();
    git(&project, &["remote", "add", "origin", &remote]);
    let hooks = project.join(".git/hooks");
    let hook = hooks.join("pre-push");
    let guard = hooks.join("pre-push.briareus-guard");
    write_exec(&guard, "#!/bin/sh\ncat >/dev/null\n");
    write_exec(
        &hook,
        "#!/bin/sh\nset -eu\nproject-quality \"$@\" || { echo 'pre-push: project hook failed' >&2; exit 1; }\ntest ! -f deny || { echo 'pre-push: denied' >&2; exit 1; }\n",
    );
    let policy = PolicyClient::local();
    for provider in ["github", "gitlab"] {
        let key = if provider == "github" {
            "repository"
        } else {
            "project"
        };
        for (name, value) in [
            (key, "team/repo"),
            ("accountId", "fixture"),
            ("transportAuthorized", "true"),
        ] {
            git(
                &project,
                &[
                    "config",
                    "--local",
                    &format!("koba.{provider}.{name}"),
                    value,
                ],
            );
        }
        let payload = PushRequest {
            provider: provider.into(),
            account_id: "fixture".into(),
            repository: "team/repo".into(),
            destination: "projects/fixture".into(),
            remote: "origin".into(),
            expected_url: remote.clone(),
            branch: provider.into(),
            expected_head: git(&project, &["rev-parse", "HEAD"]),
            hook_mode: "managed".into(),
            expected_hook_sha256: hash(&hook),
            expected_guard_sha256: hash(&guard),
            expected_remote_sha: "".into(),
            set_upstream: false,
        };
        assert_eq!(
            git_push::execute(&runtime, &policy, &payload).await,
            json!({"kind":"ok","exit_code":0})
        );
        assert_eq!(
            git(&bare, &["rev-parse", &format!("refs/heads/{provider}")]),
            payload.expected_head
        );
        assert!(
            fs::read_to_string(project.join("quality-stdin"))
                .unwrap()
                .contains(&format!("refs/heads/{provider}"))
        );
        assert_eq!(
            fs::read_to_string(project.join("quality-argv")).unwrap(),
            format!("origin\n{remote}\n")
        );
        fs::write(project.join("deny"), "").unwrap();
        let mut denied = payload.clone();
        denied.branch = format!("{provider}-denied");
        assert_eq!(
            git_push::execute(&runtime, &policy, &denied).await["kind"],
            "hook"
        );
        assert!(!git(&bare, &["show-ref"]).contains(&denied.branch));
        fs::remove_file(project.join("deny")).unwrap();
        let mut wrong = payload.clone();
        wrong.account_id = "wrong".into();
        assert_eq!(
            git_push::execute(&runtime, &policy, &wrong).await["kind"],
            "rejected"
        );
        if provider == "gitlab" {
            let custom = project.join(".githooks");
            fs::create_dir(&custom).unwrap();
            let custom_hook = custom.join("pre-push");
            fs::copy(&hook, &custom_hook).unwrap();
            git(&project, &["config", "core.hooksPath", ".githooks"]);
            let mut custom_payload = payload.clone();
            custom_payload.branch = "custom".into();
            custom_payload.hook_mode = "project".into();
            custom_payload.expected_guard_sha256.clear();
            assert_eq!(
                git_push::execute(&runtime, &policy, &custom_payload).await["kind"],
                "ok"
            );
            fs::set_permissions(&custom_hook, fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                git_push::execute(&runtime, &policy, &custom_payload).await["kind"],
                "rejected"
            );
        }
    }
}
#[tokio::test]
async fn private_http_contract_is_typed_and_authenticated() {
    let (_dir, runtime) = fixture();
    let app = git_push::router(runtime, PolicyClient::local(), "fixture-token");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/internal/git/push",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    assert_eq!(client.get(&url).send().await.unwrap().status(), 405);
    assert_eq!(
        client
            .post(&url)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let mut payload = json!({"provider":"github","account_id":"fixture","repository":"team/repo",
        "destination":"projects/../fixture","remote":"origin","expected_url":"https://example.test/team/repo.git",
        "branch":"test","expected_head":"1".repeat(40),"hook_mode":"managed",
        "expected_hook_sha256":"a".repeat(64),"expected_guard_sha256":"b".repeat(64),
        "expected_remote_sha":"","set_upstream":false});
    let response = client
        .post(&url)
        .bearer_auth("fixture-token")
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"kind":"rejected","exit_code":null})
    );
    payload["expected_url"] = json!("file:///tmp/remote.git");
    assert_eq!(
        client
            .post(&url)
            .bearer_auth("fixture-token")
            .json(&payload)
            .send()
            .await
            .unwrap()
            .status(),
        422
    );
    payload["expected_url"] = json!("https://example.test/team/repo.git");
    payload["command"] = json!("echo bad");
    assert_eq!(
        client
            .post(&url)
            .bearer_auth("fixture-token")
            .json(&payload)
            .send()
            .await
            .unwrap()
            .status(),
        422
    );
    task.abort();
}
