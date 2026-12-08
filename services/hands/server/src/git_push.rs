//! Private typed Git transport. Provider credentials and branch policy remain
//! with GitHub/GitLab. The response never includes untrusted hook output.
use crate::{
    process::{ExecRequest, ProcessRuntime},
    terminal::PolicyClient,
};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use subtle::ConstantTimeEq;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushRequest {
    pub provider: String,
    pub account_id: String,
    pub repository: String,
    pub destination: String,
    pub remote: String,
    pub expected_url: String,
    pub branch: String,
    pub expected_head: String,
    pub hook_mode: String,
    pub expected_hook_sha256: String,
    pub expected_guard_sha256: String,
    pub expected_remote_sha: String,
    pub set_upstream: bool,
}
fn clean(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.trim() == value
        && !value.chars().any(|c| c.is_control())
}
fn hex(value: &str, n: usize, optional: bool) -> bool {
    (optional && value.is_empty())
        || (value.len() == n
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
}
impl PushRequest {
    fn valid_wire(&self) -> bool {
        let url = url::Url::parse(&self.expected_url).ok();
        matches!(self.provider.as_str(), "github" | "gitlab")
            && clean(&self.account_id, 256)
            && clean(&self.repository, 1024)
            && clean(&self.destination, 4096)
            && clean(&self.branch, 1024)
            && clean(&self.remote, 256)
            && self.remote.as_bytes()[0].is_ascii_alphanumeric()
            && self
                .remote
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
            && clean(&self.expected_url, 4096)
            && !self.expected_url.chars().any(|c| c.is_whitespace())
            && url.is_some_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            && hex(&self.expected_head, 40, false)
            && matches!(self.hook_mode.as_str(), "managed" | "project")
            && hex(&self.expected_hook_sha256, 64, true)
            && hex(&self.expected_guard_sha256, 64, true)
            && hex(&self.expected_remote_sha, 40, true)
    }
}
fn result(kind: &str, code: Option<i64>) -> Value {
    json!({"kind":kind,"exit_code":code})
}
fn failed(value: &Value) -> Option<Value> {
    let code = value["exit_code"].as_i64();
    if value["timed_out"] == true {
        return Some(result("timeout", code));
    }
    if code == Some(0) {
        return None;
    }
    let detail = value["stderr"].as_str().unwrap_or("").to_lowercase();
    let status = value["stdout"].as_str().unwrap_or("").to_lowercase();
    let kind = if detail.contains("pre-push: uv is required") {
        "missing_uv"
    } else if detail.contains("pre-push") || detail.contains("hook declined") {
        "hook"
    } else if [
        "fatal: authentication failed",
        "fatal: could not read username",
        "fatal: could not read password",
        "http basic: access denied",
        "invalid username or token",
    ]
    .iter()
    .any(|s| detail.contains(s))
    {
        "auth"
    } else if ["stale info", "non-fast-forward"]
        .iter()
        .any(|s| detail.contains(s) || status.contains(s))
    {
        "ref_rejected"
    } else {
        "failed"
    };
    Some(result(kind, code))
}
fn digest_matches(path: &Path, digest: &str) -> bool {
    if digest.is_empty() {
        return fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    meta.is_file()
        && meta.permissions().mode() & 0o111 != 0
        && meta.len() <= 65536
        && fs::read(path).is_ok_and(|bytes| format!("{:x}", Sha256::digest(bytes)) == digest)
}
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

struct Execution<'a> {
    runtime: &'a ProcessRuntime,
    policy: &'a PolicyClient,
    payload: &'a PushRequest,
    parts: Vec<&'a str>,
    target: PathBuf,
}
impl<'a> Execution<'a> {
    fn new(
        runtime: &'a ProcessRuntime,
        policy: &'a PolicyClient,
        payload: &'a PushRequest,
    ) -> Option<Self> {
        let parts: Vec<_> = payload.destination.split('/').collect();
        if parts.len() < 2
            || parts[0] != "projects"
            || parts
                .iter()
                .any(|p| matches!(*p, "" | "." | "..") || p.contains('\\'))
            || payload.branch.starts_with('-')
            || (payload.provider == "github" && !payload.expected_remote_sha.is_empty())
        {
            return None;
        }
        let mut target = runtime.workspace.root().to_path_buf();
        for part in &parts {
            target.push(part);
            if fs::symlink_metadata(&target).ok()?.is_symlink() {
                return None;
            }
        }
        let git = fs::symlink_metadata(target.join(".git")).ok()?;
        if !target.is_dir() || git.is_symlink() {
            return None;
        }
        Some(Self {
            runtime,
            policy,
            payload,
            parts,
            target,
        })
    }
    async fn git(&self, args: &[&str], seconds: f64) -> anyhow::Result<Value> {
        let command = std::iter::once("git")
            .chain(args.iter().copied())
            .map(quote)
            .collect::<Vec<_>>()
            .join(" ");
        let env = BTreeMap::from([
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("LC_ALL".into(), "C".into()),
        ]);
        self.runtime
            .exec(
                ExecRequest {
                    workspace_id: self.parts[1].into(),
                    command,
                    cwd: self.parts[2..].join("/"),
                    env: Some(env),
                    timeout_seconds: seconds,
                    max_output_bytes: Some(65536),
                },
                self.policy.current().await?,
            )
            .await
    }
    async fn matches(&self, args: &[&str], expected: &str) -> anyhow::Result<bool> {
        let value = self.git(args, 30.0).await?;
        Ok(failed(&value).is_none()
            && value["stdout_truncated"] == false
            && value["stdout"].as_str().unwrap_or("").trim() == expected)
    }
    async fn hooks_match(&self) -> anyhow::Result<bool> {
        let value = self
            .git(
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                30.0,
            )
            .await?;
        if failed(&value).is_some() || value["stdout_truncated"] == true {
            return Ok(false);
        }
        let common = PathBuf::from(value["stdout"].as_str().unwrap_or("").trim());
        if !common.is_absolute()
            || common.file_name().and_then(|v| v.to_str()) != Some(".git")
            || !common.starts_with(self.runtime.workspace.root())
            || !self.target.starts_with(common.parent().unwrap_or(&common))
            || common.canonicalize().ok().as_ref() != Some(&common)
        {
            return Ok(false);
        }
        let configured = self
            .git(&["config", "--get", "core.hooksPath"], 30.0)
            .await?;
        if configured["timed_out"] == true || configured["stdout_truncated"] == true {
            return Ok(false);
        }
        let custom = configured["exit_code"] == 0;
        let default = common.join("hooks");
        let hooks = if custom {
            self.target
                .join(configured["stdout"].as_str().unwrap_or("").trim())
        } else if configured["exit_code"] == 1 {
            default.clone()
        } else {
            return Ok(false);
        };
        if !hooks.is_dir() || hooks.canonicalize().ok().as_ref() != Some(&hooks) {
            return Ok(false);
        }
        let p = self.payload;
        Ok(if p.hook_mode == "managed" {
            hooks == default
                && !p.expected_hook_sha256.is_empty()
                && !p.expected_guard_sha256.is_empty()
                && digest_matches(&hooks.join("pre-push"), &p.expected_hook_sha256)
                && digest_matches(
                    &hooks.join("pre-push.briareus-guard"),
                    &p.expected_guard_sha256,
                )
        } else {
            custom
                && hooks.starts_with(&self.target)
                && hooks != default
                && p.expected_guard_sha256.is_empty()
                && digest_matches(&hooks.join("pre-push"), &p.expected_hook_sha256)
        })
    }
    async fn preflight(&self) -> anyhow::Result<bool> {
        let p = self.payload;
        if !self
            .matches(
                &["rev-parse", "--show-toplevel"],
                &self.target.to_string_lossy(),
            )
            .await?
        {
            return Ok(false);
        }
        let key = if p.provider == "github" {
            "repository"
        } else {
            "project"
        };
        for (name, value) in [
            (key, p.repository.as_str()),
            ("accountId", &p.account_id),
            ("transportAuthorized", "true"),
        ] {
            let config = format!("koba.{}.{name}", p.provider);
            if !self
                .matches(&["config", "--local", "--get", &config], value)
                .await?
            {
                return Ok(false);
            }
        }
        for args in [
            vec!["remote", "get-url", "--all", &p.remote],
            vec!["remote", "get-url", "--push", "--all", &p.remote],
        ] {
            let value = self.git(&args, 30.0).await?;
            let remote = value["stdout"].as_str().unwrap_or("").trim();
            if failed(&value).is_some()
                || value["stdout_truncated"] == true
                || remote.trim_end_matches(".git") != p.expected_url.trim_end_matches(".git")
            {
                return Ok(false);
            }
        }
        Ok(self.hooks_match().await?
            && self
                .matches(&["check-ref-format", "--branch", &p.branch], &p.branch)
                .await?
            && self
                .matches(&["rev-parse", "HEAD"], &p.expected_head)
                .await?)
    }
    async fn push(&self) -> anyhow::Result<Value> {
        let p = self.payload;
        let reference = format!("refs/heads/{}", p.branch);
        let lease = format!("--force-with-lease={reference}:{}", p.expected_remote_sha);
        let refspec = format!("HEAD:{reference}");
        let mut args = vec!["push", "--porcelain"];
        if p.set_upstream {
            args.push("--set-upstream");
        }
        if !p.expected_remote_sha.is_empty() {
            args.push(&lease);
        }
        args.extend(["--", &p.remote, &refspec]);
        let value = self.git(&args, 600.0).await?;
        if let Some(error) = failed(&value) {
            return Ok(error);
        }
        if !self
            .matches(
                &["ls-remote", "--refs", "--", &p.remote, &reference],
                &format!("{}\t{reference}", p.expected_head),
            )
            .await
            .unwrap_or(false)
        {
            return Ok(result("uncertain", Some(0)));
        }
        Ok(result("ok", Some(0)))
    }
}
pub async fn execute(
    runtime: &ProcessRuntime,
    policy: &PolicyClient,
    payload: &PushRequest,
) -> Value {
    let Some(exec) = Execution::new(runtime, policy, payload) else {
        return result("rejected", None);
    };
    match exec.preflight().await {
        Ok(true) => exec.push().await.unwrap_or_else(|_| result("spawn", None)),
        Ok(false) => result("rejected", None),
        Err(error) => {
            if error.to_string().contains("process limit") {
                result("rejected", None)
            } else {
                result("spawn", None)
            }
        }
    }
}
#[derive(Clone)]
struct PushState {
    runtime: ProcessRuntime,
    policy: PolicyClient,
    authorization: Arc<str>,
}
pub fn router(runtime: ProcessRuntime, policy: PolicyClient, token: &str) -> Router {
    Router::new()
        .route("/internal/git/push", post(endpoint))
        .with_state(PushState {
            runtime,
            policy,
            authorization: format!("Bearer {token}").into(),
        })
}
async fn endpoint(State(state): State<PushState>, request: Request<Body>) -> Response {
    let authorization = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .map(|h| h.as_bytes())
        .unwrap_or_default();
    if state.authorization.as_ref() == "Bearer "
        || !bool::from(authorization.ct_eq(state.authorization.as_bytes()))
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"unauthorized"})),
        )
            .into_response();
    }
    let body = match to_bytes(request.into_body(), 16384).await {
        Ok(body) => body,
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({"error":"invalid request"})),
            )
                .into_response();
        }
    };
    let payload: PushRequest = match serde_json::from_slice::<PushRequest>(&body) {
        Ok(payload) if payload.valid_wire() => payload,
        _ => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error":"invalid request"})),
            )
                .into_response();
        }
    };
    Json(execute(&state.runtime, &state.policy, &payload).await).into_response()
}
