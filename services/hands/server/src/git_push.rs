//! Private typed Git transport. Provider credentials and branch policy remain
//! with GitHub/GitLab. The response never includes untrusted hook output.
use crate::{
    process::{ExecRequest, ProcessRuntime},
    terminal::OwnerPolicyReader,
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
fn valid_push_url(value: &str) -> bool {
    if !clean(value, 4096) || value.chars().any(char::is_whitespace) {
        return false;
    }
    url::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

fn valid_remote_name(remote: &str) -> bool {
    clean(remote, 256)
        && remote
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && remote
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'/' | b'-'))
}

impl PushRequest {
    fn valid_wire(&self) -> bool {
        matches!(self.provider.as_str(), "github" | "gitlab")
            && clean(&self.account_id, 256)
            && clean(&self.repository, 1024)
            && clean(&self.destination, 4096)
            && clean(&self.branch, 1024)
            && valid_remote_name(&self.remote)
            && valid_push_url(&self.expected_url)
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
fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

const AUTH_REJECTION_MARKERS: &[&str] = &[
    "fatal: authentication failed",
    "fatal: could not read username",
    "fatal: could not read password",
    "http basic: access denied",
    "invalid username or token",
];

fn failure_kind(detail: &str, status: &str) -> &'static str {
    if detail.contains("pre-push: uv is required") {
        return "missing_uv";
    }
    if contains_any(detail, &["pre-push", "hook declined"]) {
        return "hook";
    }
    if contains_any(detail, AUTH_REJECTION_MARKERS) {
        return "auth";
    }
    if contains_any(detail, &["stale info", "non-fast-forward"])
        || contains_any(status, &["stale info", "non-fast-forward"])
    {
        return "ref_rejected";
    }
    "failed"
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
    Some(result(failure_kind(&detail, &status), code))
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
    policy: &'a OwnerPolicyReader,
    payload: &'a PushRequest,
    parts: Vec<&'a str>,
    target: PathBuf,
}
impl<'a> Execution<'a> {
    fn destination_parts(payload: &'a PushRequest) -> Option<Vec<&'a str>> {
        let parts: Vec<_> = payload.destination.split('/').collect();
        if parts.len() < 2
            || parts[0] != "projects"
            || parts
                .iter()
                .any(|part| matches!(*part, "" | "." | "..") || part.contains('\\'))
            || payload.branch.starts_with('-')
            || (payload.provider == "github" && !payload.expected_remote_sha.is_empty())
        {
            return None;
        }
        Some(parts)
    }

    fn destination_target(runtime: &ProcessRuntime, parts: &[&str]) -> Option<PathBuf> {
        let mut target = runtime.workspace.root().to_path_buf();
        for part in parts {
            target.push(part);
            if fs::symlink_metadata(&target).ok()?.is_symlink() {
                return None;
            }
        }
        let git = fs::symlink_metadata(target.join(".git")).ok()?;
        (target.is_dir() && !git.is_symlink()).then_some(target)
    }

    fn new(
        runtime: &'a ProcessRuntime,
        policy: &'a OwnerPolicyReader,
        payload: &'a PushRequest,
    ) -> Option<Self> {
        let parts = Self::destination_parts(payload)?;
        let target = Self::destination_target(runtime, &parts)?;
        Some(Self {
            runtime,
            policy,
            payload,
            parts,
            target,
        })
    }
    fn git_command(args: &[&str]) -> String {
        std::iter::once("git")
            .chain(args.iter().copied())
            .map(quote)
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn isolated_git_env() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("LC_ALL".into(), "C".into()),
        ])
    }

    async fn git(&self, args: &[&str], seconds: f64) -> anyhow::Result<Value> {
        self.runtime
            .exec(
                ExecRequest {
                    workspace_id: self.parts[1].into(),
                    command: Self::git_command(args),
                    cwd: self.parts[2..].join("/"),
                    env: Some(Self::isolated_git_env()),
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
    fn valid_common_directory(&self, common: &Path) -> bool {
        common.is_absolute()
            && common.file_name().and_then(|part| part.to_str()) == Some(".git")
            && common.starts_with(self.runtime.workspace.root())
            && self.target.starts_with(common.parent().unwrap_or(common))
            && common.canonicalize().ok().as_deref() == Some(common)
    }

    async fn common_directory(&self) -> anyhow::Result<Option<PathBuf>> {
        let value = self
            .git(
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                30.0,
            )
            .await?;
        if failed(&value).is_some() || value["stdout_truncated"] == true {
            return Ok(None);
        }
        let common = PathBuf::from(value["stdout"].as_str().unwrap_or("").trim());
        Ok(self.valid_common_directory(&common).then_some(common))
    }

    fn configured_hooks_path(&self, common: &Path, configured: &Value) -> Option<(PathBuf, bool)> {
        let custom = configured["exit_code"] == 0;
        let hooks = if custom {
            self.target
                .join(configured["stdout"].as_str().unwrap_or("").trim())
        } else if configured["exit_code"] == 1 {
            common.join("hooks")
        } else {
            return None;
        };
        (hooks.is_dir() && hooks.canonicalize().ok().as_ref() == Some(&hooks))
            .then_some((hooks, custom))
    }

    async fn hooks_directory(&self, common: &Path) -> anyhow::Result<Option<(PathBuf, bool)>> {
        let configured = self
            .git(&["config", "--get", "core.hooksPath"], 30.0)
            .await?;
        if configured["timed_out"] == true || configured["stdout_truncated"] == true {
            return Ok(None);
        }
        Ok(self.configured_hooks_path(common, &configured))
    }

    fn hook_digests_match(&self, common: &Path, hooks: &Path, custom: bool) -> bool {
        let p = self.payload;
        let default = common.join("hooks");
        if p.hook_mode == "managed" {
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
        }
    }

    async fn hooks_match(&self) -> anyhow::Result<bool> {
        let Some(common) = self.common_directory().await? else {
            return Ok(false);
        };
        let Some((hooks, custom)) = self.hooks_directory(&common).await? else {
            return Ok(false);
        };
        Ok(self.hook_digests_match(&common, &hooks, custom))
    }
    async fn assert_provider_binding(&self, name: &str, expected: &str) -> anyhow::Result<bool> {
        let config = format!("koba.{}.{name}", self.payload.provider);
        self.matches(&["config", "--local", "--get", &config], expected)
            .await
    }

    async fn workspace_root_matches(&self) -> anyhow::Result<bool> {
        self.matches(
            &["rev-parse", "--show-toplevel"],
            &self.target.to_string_lossy(),
        )
        .await
    }

    fn binding_expectations(&self) -> [(&str, &str); 2] {
        let p = self.payload;
        let key = if p.provider == "github" {
            "repository"
        } else {
            "project"
        };
        [
            (key, p.repository.as_str()),
            ("transportAuthorized", "true"),
        ]
    }

    async fn local_binding_matches(&self) -> anyhow::Result<bool> {
        if !self.workspace_root_matches().await? {
            return Ok(false);
        }
        for (name, value) in self.binding_expectations() {
            if !self.assert_provider_binding(name, value).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn remote_urls_match(&self) -> anyhow::Result<bool> {
        let p = self.payload;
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
        Ok(true)
    }

    async fn revision_matches(&self) -> anyhow::Result<bool> {
        let p = self.payload;
        Ok(self
            .matches(&["check-ref-format", "--branch", &p.branch], &p.branch)
            .await?
            && self
                .matches(&["rev-parse", "HEAD"], &p.expected_head)
                .await?)
    }

    async fn preflight(&self) -> anyhow::Result<bool> {
        if !self.local_binding_matches().await? {
            return Ok(false);
        }
        if !self.remote_urls_match().await? {
            return Ok(false);
        }
        Ok(self.hooks_match().await? && self.revision_matches().await?)
    }
    fn push_options<'b>(p: &'b PushRequest, lease: &'b str, refspec: &'b str) -> Vec<&'b str> {
        let mut args = vec!["push", "--porcelain"];
        if p.set_upstream {
            args.push("--set-upstream");
        }
        if !p.expected_remote_sha.is_empty() {
            args.push(lease);
        }
        args.extend(["--", &p.remote, refspec]);
        args
    }

    async fn remote_push_confirmed(&self, reference: &str) -> bool {
        let p = self.payload;
        let expected = format!("{}\t{reference}", p.expected_head);
        self.matches(
            &["ls-remote", "--refs", "--", &p.remote, reference],
            &expected,
        )
        .await
        .unwrap_or(false)
    }

    async fn push(&self) -> anyhow::Result<Value> {
        let p = self.payload;
        let reference = format!("refs/heads/{}", p.branch);
        let lease = format!("--force-with-lease={reference}:{}", p.expected_remote_sha);
        let refspec = format!("HEAD:{reference}");
        let args = Self::push_options(p, &lease, &refspec);
        let value = self.git(&args, 600.0).await?;
        if let Some(error) = failed(&value) {
            return Ok(error);
        }
        if !self.remote_push_confirmed(&reference).await {
            return Ok(result("uncertain", Some(0)));
        }
        Ok(result("ok", Some(0)))
    }
}
pub async fn execute(
    runtime: &ProcessRuntime,
    policy: &OwnerPolicyReader,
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
    policy: OwnerPolicyReader,
    authorization: Arc<str>,
}
pub fn router(runtime: ProcessRuntime, policy: OwnerPolicyReader, token: &str) -> Router {
    Router::new()
        .route("/internal/git/push", post(endpoint))
        .with_state(PushState {
            runtime,
            policy,
            authorization: format!("Bearer {token}").into(),
        })
}
fn push_authorized(state: &PushState, request: &Request<Body>) -> bool {
    let authorization = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .map(|header| header.as_bytes())
        .unwrap_or_default();
    state.authorization.as_ref() != "Bearer "
        && bool::from(authorization.ct_eq(state.authorization.as_bytes()))
}

fn push_error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

async fn parse_push_request(request: Request<Body>) -> std::result::Result<PushRequest, Response> {
    let body = to_bytes(request.into_body(), 16384)
        .await
        .map_err(|_| push_error(StatusCode::PAYLOAD_TOO_LARGE, "invalid request"))?;
    match serde_json::from_slice::<PushRequest>(&body) {
        Ok(payload) if payload.valid_wire() => Ok(payload),
        _ => Err(push_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid request",
        )),
    }
}

async fn endpoint(State(state): State<PushState>, request: Request<Body>) -> Response {
    if !push_authorized(&state, &request) {
        return push_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let payload = match parse_push_request(request).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    Json(execute(&state.runtime, &state.policy, &payload).await).into_response()
}
