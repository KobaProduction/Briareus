mod support;
use briareus_server::{
    git_push::{self, PushRequest},
    owner_policy::Store,
    terminal::OwnerPolicyReader,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use support::fixture;
#[path = "support/postgres.rs"]
pub mod owner_pg;

async fn fixture_policy() -> (owner_pg::TestPostgres, OwnerPolicyReader) {
    let postgres = owner_pg::TestPostgres::start().await;
    let policy = OwnerPolicyReader::owned(Store::from_pool(postgres.pool()));
    (postgres, policy)
}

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
struct GitPushFixture {
    _dir: tempfile::TempDir,
    _postgres: owner_pg::TestPostgres,
    runtime: briareus_server::process::ProcessRuntime,
    policy: OwnerPolicyReader,
    project: std::path::PathBuf,
    bare: std::path::PathBuf,
    remote: String,
    hook: std::path::PathBuf,
    guard: std::path::PathBuf,
}

impl GitPushFixture {
    fn install_quality_tool(dir: &Path, runtime: &mut briareus_server::process::ProcessRuntime) {
        let tools = dir.join("tools");
        fs::create_dir(&tools).unwrap();
        write_exec(
            &tools.join("project-quality"),
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > quality-argv\ncat > quality-stdin\n",
        );
        std::sync::Arc::get_mut(&mut runtime.settings).unwrap().path =
            format!("{}:/usr/bin:/bin", tools.display());
    }

    fn initial_commit(project: &Path) {
        git(project, &["init", "--initial-branch=main"]);
        git(project, &["config", "user.name", "Fixture"]);
        git(project, &["config", "user.email", "fixture@example.test"]);
        fs::write(project.join("source"), "one").unwrap();
        git(project, &["add", "source"]);
        git(project, &["commit", "-m", "fixture"]);
    }

    fn set_provider_binding(project: &Path, provider: &str, name: &str, value: &str) {
        git(
            project,
            &[
                "config",
                "--local",
                &format!("koba.{provider}.{name}"),
                value,
            ],
        );
    }

    fn repository(
        dir: &Path,
        runtime: &briareus_server::process::ProcessRuntime,
    ) -> (std::path::PathBuf, std::path::PathBuf, String) {
        let bare = dir.join("remote.git");
        git(
            dir,
            &[
                "init",
                "--bare",
                "--initial-branch=main",
                bare.to_str().unwrap(),
            ],
        );
        let project = runtime.cwd("fixture", "").unwrap();
        Self::initial_commit(&project);
        let remote = url::Url::from_file_path(&bare).unwrap().to_string();
        git(&project, &["remote", "add", "origin", &remote]);
        (bare, project, remote)
    }

    fn install_hooks(project: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let hooks = project.join(".git/hooks");
        let hook = hooks.join("pre-push");
        let guard = hooks.join("pre-push.briareus-guard");
        write_exec(&guard, "#!/bin/sh\ncat >/dev/null\n");
        write_exec(
            &hook,
            "#!/bin/sh\nset -eu\nproject-quality \"$@\" || { echo 'pre-push: project hook failed' >&2; exit 1; }\ntest ! -f deny || { echo 'pre-push: denied' >&2; exit 1; }\n",
        );
        (hook, guard)
    }

    async fn start() -> Self {
        let (dir, mut runtime) = fixture();
        Self::install_quality_tool(dir.path(), &mut runtime);
        let (bare, project, remote) = Self::repository(dir.path(), &runtime);
        let (hook, guard) = Self::install_hooks(&project);
        let (postgres, policy) = fixture_policy().await;
        Self {
            _dir: dir,
            _postgres: postgres,
            runtime,
            policy,
            project,
            bare,
            remote,
            hook,
            guard,
        }
    }

    fn configure_provider(&self, provider: &str) {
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
            Self::set_provider_binding(&self.project, provider, name, value);
        }
    }

    fn push_request(&self, provider: &str) -> PushRequest {
        PushRequest {
            provider: provider.into(),
            account_id: "fixture".into(),
            repository: "team/repo".into(),
            destination: "projects/fixture".into(),
            remote: "origin".into(),
            expected_url: self.remote.clone(),
            branch: provider.into(),
            expected_head: git(&self.project, &["rev-parse", "HEAD"]),
            hook_mode: "managed".into(),
            expected_hook_sha256: hash(&self.hook),
            expected_guard_sha256: hash(&self.guard),
            expected_remote_sha: String::new(),
            set_upstream: false,
        }
    }

    fn assert_hook_arguments(&self, provider: &str) {
        assert!(
            fs::read_to_string(self.project.join("quality-stdin"))
                .unwrap()
                .contains(&format!("refs/heads/{provider}"))
        );
        assert_eq!(
            fs::read_to_string(self.project.join("quality-argv")).unwrap(),
            format!("origin\n{}\n", self.remote)
        );
    }

    async fn assert_successful_push(&self, provider: &str, payload: &PushRequest) {
        assert_eq!(
            git_push::execute(&self.runtime, &self.policy, payload).await,
            json!({"kind":"ok","exit_code":0})
        );
        assert_eq!(
            git(
                &self.bare,
                &["rev-parse", &format!("refs/heads/{provider}")]
            ),
            payload.expected_head
        );
        self.assert_hook_arguments(provider);
    }

    async fn assert_hook_denial(&self, provider: &str, payload: &PushRequest) {
        fs::write(self.project.join("deny"), "").unwrap();
        let mut denied = payload.clone();
        denied.branch = format!("{provider}-denied");
        assert_eq!(
            git_push::execute(&self.runtime, &self.policy, &denied).await["kind"],
            "hook"
        );
        assert!(!git(&self.bare, &["show-ref"]).contains(&denied.branch));
        fs::remove_file(self.project.join("deny")).unwrap();
    }

    async fn assert_account_reauthorization(&self, payload: &PushRequest) {
        // Current v1 intentionally allows a newly authorized account to reuse
        // the pinned repository/remote/hook transport without changing Git config.
        let mut reauthorized = payload.clone();
        reauthorized.account_id = "reauthorized-account".into();
        assert_eq!(
            git_push::execute(&self.runtime, &self.policy, &reauthorized).await["kind"],
            "ok",
        );
    }

    async fn assert_custom_hook(&self, payload: &PushRequest) {
        let custom = self.project.join(".githooks");
        fs::create_dir(&custom).unwrap();
        let custom_hook = custom.join("pre-push");
        fs::copy(&self.hook, &custom_hook).unwrap();
        git(&self.project, &["config", "core.hooksPath", ".githooks"]);
        let mut modified = payload.clone();
        modified.branch = "custom".into();
        modified.hook_mode = "project".into();
        modified.expected_guard_sha256.clear();
        assert_eq!(
            git_push::execute(&self.runtime, &self.policy, &modified).await["kind"],
            "ok"
        );
        fs::set_permissions(&custom_hook, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            git_push::execute(&self.runtime, &self.policy, &modified).await["kind"],
            "rejected"
        );
    }

    async fn provider_contract(&self, provider: &str) {
        self.configure_provider(provider);
        let payload = self.push_request(provider);
        self.assert_successful_push(provider, &payload).await;
        self.assert_hook_denial(provider, &payload).await;
        self.assert_account_reauthorization(&payload).await;
        if provider == "gitlab" {
            self.assert_custom_hook(&payload).await;
        }
    }
}

#[tokio::test]
async fn real_push_preserves_hooks_and_checks_binding() {
    let fixture = GitPushFixture::start().await;
    for provider in ["github", "gitlab"] {
        fixture.provider_contract(provider).await;
    }
}
fn private_push_payload() -> Value {
    json!({
        "provider":"github","account_id":"fixture","repository":"team/repo",
        "destination":"projects/../fixture","remote":"origin",
        "expected_url":"https://example.test/team/repo.git",
        "branch":"test","expected_head":"1".repeat(40),
        "hook_mode":"managed","expected_hook_sha256":"a".repeat(64),
        "expected_guard_sha256":"b".repeat(64),"expected_remote_sha":"",
        "set_upstream":false
    })
}

async fn start_private_endpoint(
    runtime: briareus_server::process::ProcessRuntime,
    policy: OwnerPolicyReader,
) -> (String, tokio::task::JoinHandle<()>) {
    let app = git_push::router(runtime, policy, "fixture-token");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/internal/git/push",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

async fn private_push_response(
    client: &reqwest::Client,
    url: &str,
    body: &Value,
) -> reqwest::Response {
    client
        .post(url)
        .bearer_auth("fixture-token")
        .json(body)
        .send()
        .await
        .unwrap()
}

async fn assert_private_push_auth(client: &reqwest::Client, url: &str) {
    assert_eq!(client.get(url).send().await.unwrap().status(), 405);
    assert_eq!(
        client
            .post(url)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

async fn assert_private_push_wire(client: &reqwest::Client, url: &str) {
    let mut payload = private_push_payload();
    let reply = private_push_response(client, url, &payload).await;
    assert_eq!(
        reply.json::<Value>().await.unwrap(),
        json!({"kind":"rejected","exit_code":null})
    );
    payload["expected_url"] = json!("file:///tmp/remote.git");
    assert_eq!(
        private_push_response(client, url, &payload).await.status(),
        422
    );
    payload["expected_url"] = json!("https://example.test/team/repo.git");
    payload["command"] = json!("echo bad");
    assert_eq!(
        private_push_response(client, url, &payload).await.status(),
        422
    );
}

#[tokio::test]
async fn private_http_contract_is_typed_and_authenticated() {
    let (_dir, runtime) = fixture();
    let (_postgres, policy) = fixture_policy().await;
    let (url, task) = start_private_endpoint(runtime, policy).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    assert_private_push_auth(&client, &url).await;
    assert_private_push_wire(&client, &url).await;
    task.abort();
}
