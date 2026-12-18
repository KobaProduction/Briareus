//! Shared native Git checkout, authorization and publication.
//! Provider credentials are resolved by the owning adapter, never by the filesystem layer.
use crate::{domain::Provider, mutation::require_branch};
use briareus_hand_core::HandError;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;
use uuid::Uuid;

fn snapshot() -> String {
    "snapshot".into()
}
fn origin() -> String {
    "origin".into()
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub account_id: String,
    pub repository: String,
    pub destination: String,
    #[serde(default = "snapshot")]
    pub mode: String,
    #[serde(default, rename = "ref")]
    pub reference: String,
    #[serde(default)]
    pub overwrite: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Authorize {
    pub account_id: String,
    pub repository: String,
    pub destination: String,
    #[serde(default = "origin")]
    pub remote: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubPush {
    pub account_id: String,
    pub repository: String,
    pub destination: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default = "origin")]
    pub remote: String,
    #[serde(default = "yes")]
    pub set_upstream: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabPush {
    pub account_id: String,
    pub repository: String,
    pub destination: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default = "origin")]
    pub remote: String,
    #[serde(default = "yes")]
    pub set_upstream: bool,
    #[serde(default)]
    pub expected_remote_sha: String,
}
pub enum LocalOperation {
    Checkout(Checkout),
    Authorize(Authorize),
    Push(Push),
}
pub struct Push {
    pub account_id: String,
    pub repository: String,
    pub destination: String,
    pub branch: String,
    pub remote: String,
    pub set_upstream: bool,
    pub expected_remote_sha: String,
}
impl LocalOperation {
    pub const TOOLS: &'static [&'static str] = &[
        "checkout_repository",
        "authorize_local_git",
        "push_local_git",
    ];
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        match (name, provider) {
            ("checkout_repository", _) => Self::decode(args).map(Self::Checkout),
            ("authorize_local_git", _) => Self::decode(args).map(Self::Authorize),
            ("push_local_git", Provider::GitHub) => Self::github_push(args),
            ("push_local_git", Provider::GitLab) => Self::gitlab_push(args),
            _ => Err(invalid("unknown local Git tool")),
        }
    }

    fn decode<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, HandError> {
        serde_json::from_value(v).map_err(|_| invalid("invalid local Git arguments"))
    }

    fn github_push(args: Value) -> Result<Self, HandError> {
        let v: GitHubPush = Self::decode(args)?;
        Ok(Self::Push(Push {
            account_id: v.account_id,
            repository: v.repository,
            destination: v.destination,
            branch: v.branch,
            remote: v.remote,
            set_upstream: v.set_upstream,
            expected_remote_sha: String::new(),
        }))
    }

    fn gitlab_push(args: Value) -> Result<Self, HandError> {
        let v: GitLabPush = Self::decode(args)?;
        Ok(Self::Push(Push {
            account_id: v.account_id,
            repository: v.repository,
            destination: v.destination,
            branch: v.branch,
            remote: v.remote,
            set_upstream: v.set_upstream,
            expected_remote_sha: v.expected_remote_sha,
        }))
    }

    pub fn account_id(&self) -> &str {
        match self {
            Self::Checkout(v) => &v.account_id,
            Self::Authorize(v) => &v.account_id,
            Self::Push(v) => &v.account_id,
        }
    }
    pub fn repository(&self) -> &str {
        match self {
            Self::Checkout(v) => &v.repository,
            Self::Authorize(v) => &v.repository,
            Self::Push(v) => &v.repository,
        }
    }
}
fn invalid(s: &str) -> HandError {
    HandError::Invalid(s.into())
}
fn io_error(_: std::io::Error) -> HandError {
    HandError::Runtime("local Git filesystem operation failed")
}
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}
fn remote_name(s: &str) -> Result<&str, HandError> {
    let s = s.trim();
    let s = if s.is_empty() { "origin" } else { s };
    if !s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        || !s
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._/-".contains(&c))
    {
        return Err(invalid("invalid Git remote name"));
    }
    Ok(s)
}

#[derive(Debug)]
struct GitFailure {
    auth: bool,
    code: Option<i32>,
    reason: &'static str,
}
impl GitFailure {
    fn error(self) -> HandError {
        if self.auth {
            invalid("local Git authentication failed; authorize the selected checkout")
        } else if matches!(
            self.reason,
            "hook rejected the command"
                | "remote ref rejected the update"
                | "Server preflight rejected the checkout, binding or ref"
        ) {
            invalid(&format!("local Git {} (exit {:?})", self.reason, self.code))
        } else {
            HandError::GitRuntime {
                reason: self.reason,
                code: self.code,
            }
        }
    }

    fn exited(code: Option<i32>, stderr: &str, stdout: &str) -> Self {
        let detail = stderr.to_lowercase();
        let status = stdout.to_lowercase();
        let auth = Self::authentication_error(&detail);
        let reason = Self::diagnostic_reason(&detail, &status);
        Self {
            auth: auth && !reason.starts_with("pre-push") && !reason.starts_with("hook"),
            code,
            reason,
        }
    }

    fn authentication_error(detail: &str) -> bool {
        [
            "fatal: authentication failed",
            "fatal: could not read username",
            "fatal: could not read password",
            "http basic: access denied",
            "invalid username or token",
        ]
        .iter()
        .any(|s| detail.contains(s))
    }

    fn diagnostic_reason(detail: &str, status: &str) -> &'static str {
        // Hook/provider stderr is arbitrary and can contain credentials. Only
        // emit known, static diagnostic categories, never verbatim hook output.
        if detail.contains("pre-push: uv is required") {
            "pre-push requires uv in the execution environment"
        } else if detail.contains("pre-push") || detail.contains("hook declined") {
            "hook rejected the command"
        } else if ["stale info", "non-fast-forward"]
            .iter()
            .any(|marker| detail.contains(marker) || status.contains(marker))
        {
            "remote ref rejected the update"
        } else {
            "command failed"
        }
    }
    fn failure(reason: &'static str) -> Self {
        Self {
            auth: false,
            code: None,
            reason,
        }
    }
}
fn configured_git(target: &Path, args: &[&str], auth: Option<(&str, &str)>) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(target)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_git_environment(&mut cmd);
    if let Some((scope, header)) = auth {
        cmd.env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", format!("http.{scope}.extraheader"))
            .env("GIT_CONFIG_VALUE_0", header)
            .env("GIT_CONFIG_KEY_1", "http.followRedirects")
            .env("GIT_CONFIG_VALUE_1", "false");
    }
    cmd
}

// Project hooks are repository code. Do not inherit provider/Panel/Valkey
// service secrets or ambient Git configuration from the Hand process.
const GIT_ENV_ALLOWLIST: [&str; 8] = [
    "PATH",
    "HOME",
    "LANG",
    "TERM",
    "TZ",
    "TMPDIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

fn configure_git_environment(cmd: &mut Command) {
    cmd.env_clear();
    for name in GIT_ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("LC_ALL", "C");
}

fn command_output(r: std::process::Output) -> Result<String, GitFailure> {
    if !r.status.success() {
        return Err(GitFailure::exited(
            r.status.code(),
            &String::from_utf8_lossy(&r.stderr),
            &String::from_utf8_lossy(&r.stdout),
        ));
    }
    Ok(String::from_utf8_lossy(if r.stdout.is_empty() {
        &r.stderr
    } else {
        &r.stdout
    })
    .trim()
    .to_owned())
}

async fn command(
    target: &Path,
    args: &[&str],
    auth: Option<(&str, &str)>,
    seconds: u64,
) -> Result<String, GitFailure> {
    let output = tokio::time::timeout(
        Duration::from_secs(seconds),
        configured_git(target, args, auth).output(),
    )
    .await
    .map_err(|_| GitFailure::failure("command timed out; verify remote state before retrying"))?
    .map_err(|_| GitFailure::failure("command could not start or be collected"))?;
    command_output(output)
}
async fn git(target: &Path, args: &[&str]) -> Result<String, HandError> {
    command(target, args, None, 120)
        .await
        .map_err(GitFailure::error)
}
async fn optional(target: &Path, args: &[&str]) -> Result<String, HandError> {
    match command(target, args, None, 30).await {
        Ok(v) => Ok(v),
        Err(e) if e.code == Some(1) && !e.auth => Ok(String::new()),
        Err(e) => Err(e.error()),
    }
}
fn strip_git(s: &str) -> &str {
    s.strip_suffix(".git").unwrap_or(s)
}
pub fn credential_url(remote: &str, username: &str, secret: &str) -> Result<String, HandError> {
    let mut url = reqwest::Url::parse(remote).map_err(|_| HandError::Configuration)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(HandError::Configuration);
    }
    url.set_username(username)
        .map_err(|_| HandError::Configuration)?;
    url.set_password(Some(secret))
        .map_err(|_| HandError::Configuration)?;
    Ok(url.into())
}
pub fn basic_header(username: &str, secret: &str) -> String {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    format!(
        "Authorization: Basic {}",
        STANDARD.encode(format!("{username}:{secret}"))
    )
}
fn validate_clone_base(url: &reqwest::Url) -> Result<(), HandError> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(HandError::Configuration);
    }
    Ok(())
}

fn valid_repository_segment(part: &str) -> bool {
    !matches!(part, "" | "." | "..") && !part.contains('\\') && !part.chars().any(char::is_control)
}

fn append_clone_path(url: &mut reqwest::Url, repo: &str) -> Result<(), HandError> {
    let mut path = url
        .path_segments_mut()
        .map_err(|_| HandError::Configuration)?;
    path.pop_if_empty();
    let mut parts = repo.split('/').peekable();
    while let Some(part) = parts.next() {
        if !valid_repository_segment(part) {
            return Err(invalid("invalid repository path"));
        }
        if parts.peek().is_none() {
            path.push(&format!("{part}.git"));
        } else {
            path.push(part);
        }
    }
    Ok(())
}

pub fn clone_url(base: &str, repository: &str) -> Result<String, HandError> {
    let mut url = reqwest::Url::parse(base).map_err(|_| HandError::Configuration)?;
    validate_clone_base(&url)?;
    append_clone_path(&mut url, repository.trim().trim_matches('/'))?;
    Ok(url.into())
}
pub struct CheckoutAccess<'a> {
    pub url: &'a str,
    pub auth_scope: &'a str,
    pub header: &'a str,
    pub fallback_without_auth: bool,
}
/// Git rejects or rewrites unsafe identity characters; reject before any
/// credential or configuration mutation instead of silently sanitizing them.
pub fn valid_identity(name: &str, email: &str) -> bool {
    let clean = |s: &str| {
        !s.is_empty()
            && s.trim() == s
            && !s.chars().any(|c| c.is_control() || matches!(c, '<' | '>'))
    };
    clean(name)
        && clean(email)
        && !email.chars().any(char::is_whitespace)
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
}

pub struct Authority<'a> {
    pub repository: &'a str,
    pub account_id: &'a str,
    pub url: &'a str,
    pub accepted: Vec<String>,
    pub name: &'a str,
    pub email: &'a str,
    pub credential: &'a str,
}
pub enum PushResult {
    Done(Value),
    RefreshRequired,
}
pub struct PushSelection<'a> {
    pub account_id: &'a str,
    pub repository: &'a str,
    pub expected_url: &'a str,
    pub refreshed: bool,
}

struct PushRef {
    branch: String,
    sha: String,
    head: String,
}

struct PreparedPush<'a> {
    target: PathBuf,
    remote: &'a str,
    branch: String,
    sha: String,
    head: String,
    common: PathBuf,
    hook: PathBuf,
    managed: bool,
}

/// Server is an optional toolchain executor, never a deployment prerequisite.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PushExecutorMode {
    Auto,
    Native,
    Server,
}

impl PushExecutorMode {
    fn parse(value: &str) -> Result<Self, HandError> {
        match value.trim() {
            "auto" => Ok(Self::Auto),
            "native" => Ok(Self::Native),
            "server" => Ok(Self::Server),
            _ => Err(invalid("GIT_PUSH_EXECUTOR must be auto, native or server")),
        }
    }
}

pub struct ServerPush {
    client: reqwest::Client,
    token: String,
    endpoint: String,
    mode: PushExecutorMode,
}
impl ServerPush {
    pub fn private() -> Result<Self, HandError> {
        let token = std::env::var("BRIAREUS_SERVICE_TOKEN")
            .unwrap_or_default()
            .trim()
            .to_owned();
        if token.is_empty() {
            return Err(HandError::MissingToken);
        }
        let mode = PushExecutorMode::parse(
            &std::env::var("GIT_PUSH_EXECUTOR").unwrap_or_else(|_| "auto".into()),
        )?;
        Self::new(
            token,
            "http://server-mcp-hand:8000/internal/git/push".into(),
            mode,
        )
    }

    fn new(token: String, endpoint: String, mode: PushExecutorMode) -> Result<Self, HandError> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(900))
            .build()
            .map_err(|_| HandError::Configuration)?;
        Ok(Self {
            client,
            token,
            endpoint,
            mode,
        })
    }

    /// Select BEFORE any mutating request. The existing POST-only Server route
    /// advertises Allow: POST on a read-only GET. A missing route or connection
    /// failure cannot have performed a push. Never fall back after POST.
    async fn select_server(&self) -> Result<bool, GitFailure> {
        if self.mode == PushExecutorMode::Native {
            return Ok(false);
        }
        let response = self
            .client
            .get(&self.endpoint)
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        if response.as_ref().is_ok_and(Self::advertises_post) {
            return Ok(true);
        }
        self.executor_unavailable(response)
    }

    fn advertises_post(response: &reqwest::Response) -> bool {
        response.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED
            && response
                .headers()
                .get_all(reqwest::header::ALLOW)
                .iter()
                .any(|header| {
                    header
                        .to_str()
                        .is_ok_and(|value| value.split(',').any(|method| method.trim() == "POST"))
                })
    }

    fn executor_unavailable(
        &self,
        response: Result<reqwest::Response, reqwest::Error>,
    ) -> Result<bool, GitFailure> {
        let unavailable = match response {
            Ok(response) => response.status() == reqwest::StatusCode::NOT_FOUND,
            Err(error) => error.is_connect() || error.is_timeout(),
        };
        match (unavailable, self.mode) {
            (true, PushExecutorMode::Auto) => Ok(false),
            (true, _) => Err(GitFailure::failure(
                "configured Server Git executor is unavailable; no push attempted",
            )),
            (false, _) => Err(GitFailure::failure(
                "Server Git executor capability could not be verified; no push attempted",
            )),
        }
    }

    async fn execute(&self, request: Value) -> Result<(), GitFailure> {
        let response = self
            .client
            .post(&self.endpoint)
            .bearer_auth(&self.token)
            .json(&request)
            .send()
            .await
            .map_err(|_| {
                GitFailure::failure(
                    "Server push unavailable or response lost; verify remote state before retrying",
                )
            })?;
        Self::validate_response(&response)?;
        let result: Value = response.json().await.map_err(|_| {
            GitFailure::failure("Server returned an invalid push response; verify remote state")
        })?;
        Self::result_status(result)
    }

    fn validate_response(response: &reqwest::Response) -> Result<(), GitFailure> {
        if !response.status().is_success() {
            return Err(GitFailure::failure(
                "Server rejected delegated push or returned an uncertain result; verify remote state",
            ));
        }
        // Only a fixed nonsecret status is accepted, not arbitrary remote output.
        if response.content_length().is_none_or(|n| n > 1024) {
            return Err(GitFailure::failure(
                "Server returned an invalid push response; verify remote state",
            ));
        }
        Ok(())
    }

    fn result_status(result: Value) -> Result<(), GitFailure> {
        let code = result["exit_code"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok());
        let kind = result["kind"].as_str().unwrap_or("");
        if kind == "ok" && code == Some(0) {
            return Ok(());
        }
        Err(GitFailure {
            auth: kind == "auth",
            code,
            reason: Self::result_reason(kind),
        })
    }

    fn result_reason(kind: &str) -> &'static str {
        match kind {
            "auth" => "authentication failed",
            "hook" => "hook rejected the command",
            "missing_uv" => "pre-push requires uv in the execution environment",
            "ref_rejected" => "remote ref rejected the update",
            "rejected" => "Server preflight rejected the checkout, binding or ref",
            "timeout" => "Server push timed out; verify remote state before retrying",
            "spawn" => "Server command could not start or be collected",
            "failed" => "Server Git command failed",
            "uncertain" => {
                "Server could not verify the remote ref; verify remote state before retrying"
            }
            _ => "Server returned an invalid push response; verify remote state",
        }
    }
}

// Account selection and config updates must not interleave within one Hand.
// Each node has its own workspace and provider Hand; explicit Git commands
// remain under the user's control, outside this authorization transaction.
static AUTHORIZE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct LocalGit<'a> {
    root: PathBuf,
    provider: Provider,
    reserved: &'a BTreeSet<String>,
    server_push: Option<&'a ServerPush>,
}
impl<'a> LocalGit<'a> {
    pub fn new(
        root: &Path,
        provider: Provider,
        reserved: &'a BTreeSet<String>,
    ) -> Result<Self, HandError> {
        if !root.is_absolute() {
            return Err(invalid("SERVER_MOUNT_PATH must be absolute"));
        }
        fs::create_dir_all(root).map_err(io_error)?;
        Ok(Self {
            root: root.canonicalize().map_err(io_error)?,
            provider,
            reserved,
            server_push: None,
        })
    }
    pub fn with_server_push(mut self, executor: Option<&'a ServerPush>) -> Self {
        self.server_push = executor;
        self
    }
    fn resource_key(&self) -> &'static str {
        if self.provider == Provider::GitHub {
            "repository"
        } else {
            "project"
        }
    }
    fn credential_file(&self) -> &'static str {
        if self.provider == Provider::GitHub {
            "koba-credentials"
        } else {
            "koba-gitlab-credentials"
        }
    }
    fn marker(&self) -> &'static str {
        if self.provider == Provider::GitHub {
            "# koba-managed-local-git-guard"
        } else {
            "# koba-managed-gitlab-local-git-guard"
        }
    }
    fn prefix(&self) -> String {
        format!("koba.{}.", self.provider.id())
    }
    fn destination(&self, destination: &str) -> Result<PathBuf, HandError> {
        let normalized = destination.trim().replace('\\', "/");
        Self::validate_mount_input(&normalized)?;
        let path = self.resolve_mount_components(&normalized)?;
        if path == self.root {
            return Err(invalid("operation on mount root is forbidden"));
        }
        Ok(path)
    }

    fn validate_mount_input(normalized: &str) -> Result<(), HandError> {
        if normalized.is_empty()
            || normalized.starts_with('/')
            || normalized.as_bytes().get(1) == Some(&b':')
        {
            return Err(invalid("destination must be relative to SERVER_MOUNT_PATH"));
        }
        Ok(())
    }

    fn resolve_mount_components(&self, normalized: &str) -> Result<PathBuf, HandError> {
        let mut path = self.root.clone();
        for part in Path::new(normalized).components() {
            match part {
                Component::Normal(p) => {
                    path.push(p);
                    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                        return Err(invalid("symlinked workspace path is not allowed"));
                    }
                }
                _ => return Err(invalid("destination escapes or aliases the server mount")),
            }
        }
        Ok(path)
    }

    fn relative(&self, p: &Path) -> Result<String, HandError> {
        Ok(p.strip_prefix(&self.root)
            .map_err(|_| invalid("workspace escapes mount"))?
            .to_string_lossy()
            .into_owned())
    }
    fn checkout_path(&self, s: &str) -> Result<PathBuf, HandError> {
        let p = self.destination(s)?;
        let metadata = fs::symlink_metadata(p.join(".git"))
            .map_err(|_| invalid("destination is not a Git checkout"))?;
        if metadata.file_type().is_symlink() {
            return Err(invalid("symlinked Git directory is forbidden"));
        }
        Ok(p)
    }
    pub async fn checkout(
        &self,
        input: &Checkout,
        access: CheckoutAccess<'_>,
    ) -> Result<Value, HandError> {
        let mode = Self::checkout_mode(input)?;
        let target = self.destination(&input.destination)?;
        self.validate_checkout_target(&mode, &target, input)?;
        let parent = target.parent().ok_or(HandError::Configuration)?;
        fs::create_dir_all(parent).map_err(io_error)?;
        let stage = parent.join(format!(".checkout-{}", Uuid::new_v4()));
        let auth_mode = Self::clone_checkout(parent, &stage, &mode, input, access).await?;
        let finish = Self::finish_checkout(&stage, &target, &mode, input.overwrite);
        Self::remove_checkout_stage(&stage);
        finish?;
        self.checkout_receipt(&target, &mode, &input.reference, auth_mode)
    }

    fn checkout_mode(v: &Checkout) -> Result<String, HandError> {
        let mode = v.mode.trim().to_lowercase();
        if !matches!(mode.as_str(), "snapshot" | "git") {
            return Err(invalid("mode must be snapshot or git"));
        }
        Ok(mode)
    }

    fn validate_checkout_target(
        &self,
        mode: &str,
        target: &Path,
        v: &Checkout,
    ) -> Result<(), HandError> {
        if mode == "git" {
            let name = Self::canonical_repository_name(&v.repository);
            if name.is_empty() || self.relative(target)? != format!("projects/{name}") {
                return Err(invalid(
                    "Git checkout must use canonical destination projects/<repository-name-lowercase>",
                ));
            }
        }
        if target.exists() && !v.overwrite {
            return Err(invalid("destination already exists"));
        }
        Ok(())
    }

    fn canonical_repository_name(repository: &str) -> String {
        repository
            .trim()
            .trim_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_lowercase()
    }

    fn clone_checkout_args<'v>(
        stage: &'v Path,
        mode: &str,
        v: &'v Checkout,
        access: &CheckoutAccess<'v>,
    ) -> Result<Vec<&'v str>, HandError> {
        let stage_s = stage.to_str().ok_or(HandError::Configuration)?;
        let mut args = vec!["clone"];
        if mode == "snapshot" {
            args.extend(["--depth", "1", "--no-tags"]);
        }
        if !v.reference.is_empty() {
            args.extend(["--branch", v.reference.as_str()]);
        }
        args.extend(["--", access.url, stage_s]);
        Ok(args)
    }

    async fn clone_checkout(
        parent: &Path,
        stage: &Path,
        mode: &str,
        v: &Checkout,
        access: CheckoutAccess<'_>,
    ) -> Result<&'static str, HandError> {
        let args = Self::clone_checkout_args(stage, mode, v, &access)?;
        let auth = (!access.header.is_empty()).then_some((access.auth_scope, access.header));
        let mut auth_mode = match auth {
            Some(_) => "authenticated",
            None => "anonymous",
        };
        let mut result = command(parent, &args, auth, 300).await;
        if result.as_ref().is_err_and(|e| e.auth) && auth.is_some() && access.fallback_without_auth
        {
            Self::clear_partial_clone(stage)?;
            result = command(parent, &args, None, 300).await;
            auth_mode = "anonymous_fallback";
        }
        if let Err(error) = result {
            Self::remove_checkout_stage(stage);
            return Err(error.error());
        }
        Ok(auth_mode)
    }

    fn clear_partial_clone(stage: &Path) -> Result<(), HandError> {
        if stage.exists() {
            fs::remove_dir_all(stage).map_err(io_error)?;
        }
        Ok(())
    }

    fn finish_checkout(
        stage: &Path,
        target: &Path,
        mode: &str,
        overwrite: bool,
    ) -> Result<(), HandError> {
        if mode == "snapshot" {
            fs::remove_dir_all(stage.join(".git")).map_err(io_error)?;
        }
        if target.exists() {
            if !overwrite {
                return Err(invalid("destination appeared during checkout"));
            }
            return Self::replace_checkout(stage, target);
        }
        fs::rename(stage, target).map_err(io_error)
    }

    fn replace_checkout(stage: &Path, target: &Path) -> Result<(), HandError> {
        let parent = target.parent().ok_or(HandError::Configuration)?;
        let backup = parent.join(format!(".checkout-replaced-{}", Uuid::new_v4()));
        fs::rename(target, &backup).map_err(io_error)?;
        if let Err(e) = fs::rename(stage, target) {
            fs::rename(&backup, target).map_err(io_error)?;
            return Err(io_error(e));
        }
        if backup.is_dir() {
            fs::remove_dir_all(backup).map_err(io_error)?;
        } else {
            fs::remove_file(backup).map_err(io_error)?;
        }
        Ok(())
    }

    fn remove_checkout_stage(stage: &Path) {
        if stage.exists() {
            let _ = fs::remove_dir_all(stage);
        }
    }

    fn checkout_receipt(
        &self,
        target: &Path,
        mode: &str,
        reference: &str,
        auth_mode: &str,
    ) -> Result<Value, HandError> {
        let relative = self.relative(target)?;
        let mut result = json!({"path":relative,"mode":mode,"ref":reference,"git_metadata":mode=="git","auth_mode":auth_mode});
        if mode == "git" {
            result["local_git_hint"] = json!(format!(
                "For authorize_local_git and push_local_git, pass destination='{relative}' exactly; it is relative to SERVER_MOUNT_PATH, never an absolute terminal cwd."
            ));
        }
        Ok(result)
    }

    async fn check_remote(
        &self,
        target: &Path,
        remote: &str,
        accepted: &[String],
    ) -> Result<(), HandError> {
        for push in [false, true] {
            let mut args = vec!["remote", "get-url"];
            if push {
                args.push("--push");
            }
            args.extend(["--all", remote]);
            let result = git(target, &args).await?;
            let mut lines = result.lines();
            let url = lines.next().unwrap_or_default();
            if lines.next().is_some() || !accepted.iter().any(|a| strip_git(a) == strip_git(url)) {
                return Err(invalid(
                    "workspace remote does not match the selected repository",
                ));
            }
        }
        Ok(())
    }
    async fn common_git_dir(&self, target: &Path) -> Result<PathBuf, HandError> {
        let top = git(target, &["rev-parse", "--show-toplevel"]).await?;
        let common = git(
            target,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await?;
        let common = PathBuf::from(common);
        let worktree = PathBuf::from(git(target, &["rev-parse", "--absolute-git-dir"]).await?);
        if Path::new(&top) != target || !self.is_owned_git_directory(target, &common, &worktree) {
            return Err(invalid(
                "Git common directory is not an owned workspace checkout",
            ));
        }
        Ok(common)
    }

    fn is_owned_git_directory(&self, target: &Path, common: &Path, worktree: &Path) -> bool {
        let safe = |p: &Path| {
            p.starts_with(&self.root)
                && p.is_dir()
                && p.canonicalize().is_ok_and(|resolved| resolved == p)
        };
        safe(common)
            && safe(worktree)
            && common.file_name().and_then(|n| n.to_str()) == Some(".git")
            && common
                .parent()
                .is_some_and(|parent| target.starts_with(parent))
            && (worktree == common || worktree.starts_with(common.join("worktrees")))
    }

    /// Return the effective pre-push hook and whether Briareus owns its wrapper.
    /// A project-owned custom hooksPath is safe only when no extra reserved
    /// branch guard is required. Never rewrite a tracked project hook directory.
    async fn hook(&self, target: &Path, common: &Path) -> Result<(PathBuf, bool), HandError> {
        let default = common.join("hooks");
        let hooks = optional(target, &["config", "--get", "core.hooksPath"]).await?;
        let (parent, managed) = self.resolve_hooks_path(target, default, &hooks)?;
        let hook = parent.join("pre-push");
        Self::validate_hook_paths(&parent, &hook, managed)?;
        Self::validate_project_hook(&hook, managed)?;
        Ok((hook, managed))
    }

    fn resolve_hooks_path(
        &self,
        target: &Path,
        default: PathBuf,
        hooks: &str,
    ) -> Result<(PathBuf, bool), HandError> {
        Ok(if hooks.is_empty() {
            (default, true)
        } else {
            let path = target.join(hooks);
            if path == default && !path.is_symlink() {
                (default, true)
            } else if self.reserved.is_empty()
                && path.starts_with(target)
                && path.is_dir()
                && path.canonicalize().is_ok_and(|p| p == path)
            {
                (path, false)
            } else {
                return Err(invalid(
                    "custom core.hooksPath is unsafe or requires explicit reserved-branch integration; existing hooks left unchanged",
                ));
            }
        })
    }

    fn hook_paths(parent: &Path, hook: &Path, managed: bool) -> Vec<PathBuf> {
        let mut paths = vec![parent.to_path_buf(), hook.to_path_buf()];
        if managed {
            paths.extend([
                parent.join("pre-push.briareus-project"),
                parent.join("pre-push.briareus-guard"),
            ]);
        }
        paths
    }

    fn validate_hook_paths(parent: &Path, hook: &Path, managed: bool) -> Result<(), HandError> {
        for path in Self::hook_paths(parent, hook, managed) {
            match fs::symlink_metadata(&path) {
                Ok(meta)
                    if meta.file_type().is_symlink()
                        || (path != parent && !meta.is_file())
                        || (path == parent && !meta.is_dir()) =>
                {
                    return Err(invalid("refusing unsafe Git hook path"));
                }
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(io_error(e)),
            }
        }
        Ok(())
    }

    fn validate_project_hook(hook: &Path, managed: bool) -> Result<(), HandError> {
        if !managed && hook.exists() {
            use std::os::unix::fs::PermissionsExt;
            if fs::metadata(hook).map_err(io_error)?.permissions().mode() & 0o111 == 0 {
                return Err(invalid(
                    "existing project pre-push hook is not executable; explicit integration required",
                ));
            }
        }
        Ok(())
    }

    fn guard_for(&self, reserved: &str) -> String {
        format!(
            "#!/bin/sh\n{}\nset -eu\nreserved={}\nwhile read local_ref local_oid remote_ref remote_oid; do\n case \"$remote_ref\" in\n refs/heads/*) branch=${{remote_ref#refs/heads/}} ;;\n *) continue ;;\n esac\n lower=$(printf \"%s\" \"$branch\" | LC_ALL=C tr '[:upper:]' '[:lower:]')\n case \"$reserved\" in\n *\" $lower \"*) echo \"push to reserved branch denied: $branch\" >&2; exit 1 ;;\n esac\ndone\n",
            self.marker(),
            reserved
        )
    }

    fn guard(&self) -> String {
        let reserved = format!(
            " {} ",
            self.reserved
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<Vec<_>>()
                .join(" ")
        );
        self.guard_for(&shell_quote(&reserved))
    }

    fn is_legacy_guard(&self, content: &str) -> bool {
        content
            .lines()
            .nth(3)
            .and_then(|s| s.strip_prefix("reserved="))
            .is_some_and(|v| {
                v.strip_prefix("' ")
                    .and_then(|v| v.strip_suffix(" '"))
                    .is_some_and(|v| !v.contains('\'') && !v.chars().any(char::is_control))
                    && content == self.guard_for(v)
            })
    }

    fn wrapper(project: bool) -> String {
        let project_check = if project {
            r#"if [ ! -f "$project" ] || [ -L "$project" ] || [ ! -x "$project" ]; then
  echo 'pre-push: preserved project hook missing or unsafe' >&2
  exit 1
fi
"$project" "$@" < "$input" || { echo "pre-push: project hook failed" >&2; exit 1; }
"#
        } else {
            ""
        };
        [Self::wrapper_base(), project_check].concat()
    }

    fn wrapper_base() -> &'static str {
        concat!(
            "#!/bin/sh\n",
            "# briareus-managed-pre-push-wrapper-v1\n",
            "set -eu\n",
            "dir=$(dirname \"$0\")\n",
            "guard=\"$dir/pre-push.briareus-guard\"\n",
            "project=\"$dir/pre-push.briareus-project\"\n",
            "if [ ! -f \"$guard\" ] || [ -L \"$guard\" ] || [ ! -x \"$guard\" ]; then\n",
            "  echo 'pre-push: Briareus guard missing or unsafe' >&2\n",
            "  exit 1\n",
            "fi\n",
            "umask 077\n",
            "input=$(mktemp)\n",
            "trap 'rm -f \"$input\"' EXIT\n",
            "trap 'exit 1' HUP INT TERM\n",
            "cat > \"$input\"\n",
            "\"$guard\" \"$@\" < \"$input\" || { echo \"pre-push: Briareus guard denied push\" >&2; exit 1; }\n",
        )
    }

    fn install_hook(&self, hook: &Path) -> Result<(), HandError> {
        let parent = hook.parent().ok_or(HandError::Configuration)?;
        fs::create_dir_all(parent).map_err(io_error)?;
        let project = parent.join("pre-push.briareus-project");
        let guard = parent.join("pre-push.briareus-guard");
        let (has_project, current_wrapper) = self.preserve_project_hook(hook, &project, &guard)?;
        self.ensure_current_guard(&guard)?;
        if !current_wrapper {
            atomic_write(hook, &Self::wrapper(has_project), 0o700)?;
        }
        Ok(())
    }

    fn preserve_project_hook(
        &self,
        hook: &Path,
        project: &Path,
        guard: &Path,
    ) -> Result<(bool, bool), HandError> {
        if !hook.exists() {
            return Self::missing_hook(project, guard);
        }
        let has_project = project.exists();
        let (known_wrapper, current, known_guard) = self.classify_hook(hook, has_project)?;
        if !known_wrapper && !known_guard {
            Self::preserve_unmanaged_hook(hook, project, guard)?;
            return Ok((true, current));
        }
        if known_guard && has_project {
            return Err(invalid(
                "ambiguous legacy Git hook backup; existing checks left unchanged",
            ));
        }
        Ok((has_project, current))
    }

    fn classify_hook(
        &self,
        hook: &Path,
        has_project: bool,
    ) -> Result<(bool, bool, bool), HandError> {
        let data = fs::read(hook).map_err(io_error)?;
        let known_wrapper = data == Self::wrapper(has_project).as_bytes();
        let executable_wrapper = known_wrapper && Self::hook_executable(hook)?;
        let known_guard =
            std::str::from_utf8(&data).is_ok_and(|source| self.is_legacy_guard(source));
        Ok((known_wrapper, executable_wrapper, known_guard))
    }

    fn missing_hook(project: &Path, guard: &Path) -> Result<(bool, bool), HandError> {
        if project.exists() || guard.exists() {
            return Err(invalid(
                "incomplete Git hook composition; existing checks left unchanged",
            ));
        }
        Ok((false, false))
    }

    fn hook_executable(hook: &Path) -> Result<bool, HandError> {
        use std::os::unix::fs::PermissionsExt;
        Ok(fs::metadata(hook).map_err(io_error)?.permissions().mode() & 0o111 != 0)
    }

    fn preserve_unmanaged_hook(hook: &Path, project: &Path, guard: &Path) -> Result<(), HandError> {
        if project.exists() || guard.exists() {
            return Err(invalid(
                "existing Briareus hook composition changed; refusing to overwrite project checks",
            ));
        }
        if !Self::hook_executable(hook)? {
            return Err(invalid(
                "existing project pre-push hook is not executable; explicit integration required",
            ));
        }
        // Hard link preserves original bytes/mode without a window with no active hook.
        fs::hard_link(hook, project).map_err(io_error)
    }

    fn ensure_current_guard(&self, guard: &Path) -> Result<(), HandError> {
        let content = self.guard();
        if !fs::read_to_string(guard).is_ok_and(|existing| existing == content)
            || !Self::hook_executable(guard).unwrap_or(false)
        {
            atomic_write(guard, &content, 0o700)?;
        }
        Ok(())
    }
    async fn config(target: &Path, key: &str, value: &str) -> Result<(), HandError> {
        git(target, &["config", "--local", "--replace-all", key, value]).await?;
        Ok(())
    }
    // Linked worktrees share common Git credentials. Reconnecting a provider or
    // changing the selected account must not require deleting those worktrees.
    // Worktree-specific overrides still cannot shadow managed credentials.
    async fn identity_preflight(&self, target: &Path) -> Result<(), HandError> {
        let worktree = optional(
            target,
            &[
                "config",
                "--local",
                "--bool",
                "--get",
                "extensions.worktreeConfig",
            ],
        )
        .await?;
        if worktree == "true" && Self::worktree_has_identity_overrides(target).await? {
            return Err(invalid(
                "worktree-specific Git identity or credential overrides conflict with shared authorization; reconcile those settings before authorizing",
            ));
        }
        Ok(())
    }

    async fn worktree_has_identity_overrides(target: &Path) -> Result<bool, HandError> {
        let pattern = r"^(user\.(name|email|useconfigonly)|author\.(name|email)|committer\.(name|email)|credential\.(helper|usehttppath)|koba\.(github|gitlab)\.)";
        let args = [
            "config",
            "--worktree",
            "--name-only",
            "--get-regexp",
            pattern,
        ];
        Ok(!optional(target, &args).await?.is_empty())
    }
    async fn verify_identity(target: &Path, name: &str, email: &str) -> Result<(), HandError> {
        let prefix = format!("{name} <{email}> ");
        for kind in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
            let ident = git(target, &["var", kind]).await?;
            if !ident.starts_with(&prefix) {
                return Err(invalid(
                    "effective Git author or committer differs from the required commit identity",
                ));
            }
        }
        Ok(())
    }
    pub async fn authorize(
        &self,
        destination: &str,
        remote: &str,
        authority: Authority<'_>,
    ) -> Result<Value, HandError> {
        let target = self.checkout_path(destination)?;
        let remote = remote_name(remote)?;
        self.check_remote(&target, remote, &authority.accepted)
            .await?;
        let common = self.common_git_dir(&target).await?;
        let _authorization = AUTHORIZE_LOCK.lock().await;
        self.check_remote(&target, remote, &authority.accepted)
            .await?;
        let (hook, managed) = self.hook(&target, &common).await?;
        self.validate_authorization(&target, remote, &authority)
            .await?;
        self.prepare_authorization_hook(&hook, managed)?;
        self.persist_authorization(&target, &common, remote, &authority)
            .await?;
        self.authorization_receipt(&target, remote, &authority)
            .await
    }

    fn prepare_authorization_hook(&self, hook: &Path, managed: bool) -> Result<(), HandError> {
        fs::create_dir_all(hook.parent().ok_or(HandError::Configuration)?).map_err(io_error)?;
        if managed {
            self.install_hook(hook)?;
        }
        Ok(())
    }

    async fn validate_authorization(
        &self,
        target: &Path,
        remote: &str,
        a: &Authority<'_>,
    ) -> Result<(), HandError> {
        let push_url = optional(
            target,
            &["config", "--get", &format!("remote.{remote}.pushurl")],
        )
        .await?;
        if !push_url.is_empty() && strip_git(&push_url) != strip_git(a.url) {
            return Err(invalid(
                "explicit pushurl must match selected provider HTTPS repository",
            ));
        }
        if !valid_identity(a.name, a.email) || a.credential.is_empty() {
            return Err(invalid(
                "provider did not return a usable Git commit name and email",
            ));
        }
        self.identity_preflight(target).await
    }

    async fn persist_authorization(
        &self,
        target: &Path,
        common: &Path,
        remote: &str,
        a: &Authority<'_>,
    ) -> Result<(), HandError> {
        let prefix = self.prefix();
        let credential = common.join(self.credential_file());
        Self::config(target, &format!("{prefix}transportAuthorized"), "false").await?;
        atomic_write(&credential, &format!("{}\n", a.credential), 0o600)?;
        let helper = format!(
            "store --file={}",
            shell_quote(credential.to_str().ok_or(HandError::Configuration)?)
        );
        Self::configure_commit_identity(target, a).await?;
        self.configure_provider_binding(target, remote, &helper, a)
            .await?;
        Self::remove_old_account_key(target, &format!("{prefix}accountId")).await?;
        self.check_remote(target, remote, &[a.url.to_owned()])
            .await?;
        Self::verify_identity(target, a.name, a.email).await?;
        Self::config(target, &format!("{prefix}transportAuthorized"), "true").await
    }

    async fn configure_commit_identity(target: &Path, a: &Authority<'_>) -> Result<(), HandError> {
        for (key, value) in [
            ("user.name", a.name),
            ("user.email", a.email),
            ("author.name", a.name),
            ("author.email", a.email),
            ("committer.name", a.name),
            ("committer.email", a.email),
            ("user.useConfigOnly", "true"),
        ] {
            Self::config(target, key, value).await?;
        }
        Ok(())
    }

    async fn configure_provider_binding(
        &self,
        target: &Path,
        remote: &str,
        helper: &str,
        a: &Authority<'_>,
    ) -> Result<(), HandError> {
        for (key, value) in [
            (format!("remote.{remote}.url"), a.url),
            ("credential.helper".into(), helper),
            ("credential.useHttpPath".into(), "true"),
            (
                format!("{}{}", self.prefix(), self.resource_key()),
                a.repository,
            ),
        ] {
            Self::config(target, &key, value).await?;
        }
        Ok(())
    }

    async fn remove_old_account_key(target: &Path, key: &str) -> Result<(), HandError> {
        // Provider selection is verified afresh by the owning Hand.
        if !optional(target, &["config", "--local", "--get", key])
            .await?
            .is_empty()
        {
            git(target, &["config", "--local", "--unset-all", key]).await?;
        }
        Ok(())
    }

    async fn authorization_receipt(
        &self,
        target: &Path,
        remote: &str,
        a: &Authority<'_>,
    ) -> Result<Value, HandError> {
        let branch = git(target, &["branch", "--show-current"]).await?;
        let mut result = json!({"authorized":true,"workspace":self.relative(target)?,"remote":remote,"remote_url":a.url,"branch":branch,"account_id":a.account_id,"credential_storage":"git_credential_store","credential_file":format!(".git/{}",self.credential_file()),"push_mode":"ordinary_git"});
        result[self.resource_key()] = json!(a.repository);
        result["git_identity"] = json!({"name":a.name,"email":a.email,"author_verified":true,"committer_verified":true,"scope":"common_git_directory"});
        Ok(result)
    }

    pub async fn push(
        &self,
        v: &Push,
        selection: PushSelection<'_>,
    ) -> Result<PushResult, HandError> {
        let prepared = self.prepare_push(v, &selection).await?;
        let executor = self.push_executor().await?;
        let pushed = match executor {
            Some(server) => {
                server
                    .execute(self.delegated_request(v, &prepared, &selection)?)
                    .await
            }
            None => prepared.push_native(v.set_upstream).await,
        };
        match pushed {
            Ok(()) => (),
            Err(e) if e.auth && !selection.refreshed => return Ok(PushResult::RefreshRequired),
            Err(e) => return Err(e.error()),
        }
        let receipt = self.push_receipt(&prepared, &selection, executor.is_some())?;
        Ok(PushResult::Done(receipt))
    }

    async fn prepare_push<'v>(
        &self,
        v: &'v Push,
        selection: &PushSelection<'_>,
    ) -> Result<PreparedPush<'v>, HandError> {
        let target = self.checkout_path(&v.destination)?;
        let remote = remote_name(&v.remote)?;
        self.verify_transport_binding(&target, selection.repository)
            .await?;
        self.check_remote(&target, remote, &[selection.expected_url.into()])
            .await?;
        let branch = self.resolve_push_branch(&target, &v.branch).await?;
        let sha = checked_lease_sha(&v.expected_remote_sha)?;
        let directories = self.prepare_push_directories(&target).await?;
        let head = git(&target, &["rev-parse", "HEAD"]).await?;
        let refs = PushRef { branch, sha, head };
        Ok(PreparedPush::from_refs(target, remote, directories, refs))
    }

    async fn prepare_push_directories(&self, target: &Path) -> Result<PushDirectories, HandError> {
        let common = self.common_git_dir(target).await?;
        let (hook, managed) = self.hook(target, &common).await?;
        if managed {
            self.install_hook(&hook)?;
        }
        Ok(PushDirectories {
            common,
            hook,
            managed,
        })
    }

    async fn verify_transport_binding(
        &self,
        target: &Path,
        repository: &str,
    ) -> Result<(), HandError> {
        let prefix = self.prefix();
        for (key, value) in [
            (self.resource_key(), repository),
            ("transportAuthorized", "true"),
        ] {
            let args = ["config", "--local", "--get", &format!("{prefix}{key}")];
            if optional(target, &args).await? != value {
                return Err(invalid(
                    "workspace is not authorized for this account/repository; call authorize_local_git first",
                ));
            }
        }
        Ok(())
    }

    async fn resolve_push_branch(
        &self,
        target: &Path,
        requested: &str,
    ) -> Result<String, HandError> {
        let current = if requested.trim().is_empty() {
            git(target, &["branch", "--show-current"]).await?
        } else {
            requested.trim().into()
        };
        let branch = require_branch(&current, self.reserved)?;
        git(target, &["check-ref-format", "--branch", branch]).await?;
        Ok(branch.into())
    }

    async fn push_executor(&self) -> Result<Option<&ServerPush>, HandError> {
        match self.server_push {
            Some(server) if server.select_server().await.map_err(GitFailure::error)? => {
                Ok(Some(server))
            }
            _ => Ok(None),
        }
    }

    fn delegated_request(
        &self,
        v: &Push,
        prepared: &PreparedPush<'_>,
        selection: &PushSelection<'_>,
    ) -> Result<Value, HandError> {
        let (mode, hook, guard) = prepared.hook_proof()?;
        Ok(json!({
            "destination": self.relative(&prepared.target)?,
            "provider": self.provider.id(),
            "account_id": selection.account_id,
            "repository": selection.repository,
            "remote": prepared.remote,
            "expected_url": selection.expected_url,
            "branch": prepared.branch,
            "expected_head": prepared.head,
            "hook_mode": mode,
            "expected_hook_sha256": hook,
            "expected_guard_sha256": guard,
            "expected_remote_sha": prepared.sha,
            "set_upstream": v.set_upstream
        }))
    }

    fn push_receipt(
        &self,
        p: &PreparedPush<'_>,
        s: &PushSelection<'_>,
        delegated: bool,
    ) -> Result<Value, HandError> {
        let backend = if delegated { "server" } else { "native" };
        let mut result = json!({"pushed":true,"credential_refreshed":s.refreshed,"workspace":self.relative(&p.target)?,"remote":p.remote,"branch":p.branch,"head":p.head,"account_id":s.account_id,"git_output":"Git push completed","execution_backend":backend});
        result[self.resource_key()] = json!(s.repository);
        if self.provider == Provider::GitHub {
            result["credential_storage"] = json!("none");
        } else {
            result["force_with_lease"] = json!(!p.sha.is_empty());
            result["expected_remote_sha"] = json!((!p.sha.is_empty()).then_some(&p.sha));
        }
        Ok(result)
    }
}

fn checked_lease_sha(input: &str) -> Result<String, HandError> {
    let sha = input.trim().to_lowercase();
    if !sha.is_empty() && (sha.len() != 40 || !sha.bytes().all(|c| c.is_ascii_hexdigit())) {
        return Err(invalid(
            "expected_remote_sha must be a 40-character hexadecimal commit SHA",
        ));
    }
    Ok(sha)
}

struct PushDirectories {
    common: PathBuf,
    hook: PathBuf,
    managed: bool,
}

impl<'a> PreparedPush<'a> {
    fn from_refs(target: PathBuf, remote: &'a str, dirs: PushDirectories, refs: PushRef) -> Self {
        Self {
            target,
            remote,
            branch: refs.branch,
            sha: refs.sha,
            head: refs.head,
            common: dirs.common,
            hook: dirs.hook,
            managed: dirs.managed,
        }
    }

    fn hook_proof(&self) -> Result<(&'static str, String, String), HandError> {
        let mode = if self.managed { "managed" } else { "project" };
        let hook = if self.hook.exists() {
            hook_digest(&fs::read(&self.hook).map_err(io_error)?)
        } else {
            String::new()
        };
        let guard = if self.managed {
            hook_digest(
                &fs::read(self.common.join("hooks/pre-push.briareus-guard")).map_err(io_error)?,
            )
        } else {
            String::new()
        };
        Ok((mode, hook, guard))
    }

    async fn push_native(&self, set_upstream: bool) -> Result<(), GitFailure> {
        let lease = format!("--force-with-lease=refs/heads/{}:{}", self.branch, self.sha);
        let refspec = format!("HEAD:refs/heads/{}", self.branch);
        let mut args = vec!["push", "--porcelain"];
        if set_upstream {
            args.push("--set-upstream");
        }
        if !self.sha.is_empty() {
            args.push(&lease);
        }
        args.extend(["--", self.remote, &refspec]);
        command(&self.target, &args, None, 600).await?;
        self.verify_pushed_ref().await
    }

    async fn verify_pushed_ref(&self) -> Result<(), GitFailure> {
        let refname = format!("refs/heads/{}", self.branch);
        let args = ["ls-remote", "--refs", "--", self.remote, &refname];
        match command(&self.target, &args, None, 30).await {
            Ok(observed) if observed == format!("{}\t{refname}", self.head) => Ok(()),
            _ => Err(GitFailure::failure(
                "could not verify remote ref after native push; verify remote state before retrying",
            )),
        }
    }
}

fn hook_digest(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn write_new_file(temp: &Path, content: &str, mode: u32) -> Result<(), HandError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(mode)
        .open(temp)
        .map_err(io_error)?;
    f.write_all(content.as_bytes()).map_err(io_error)?;
    f.sync_all().map_err(io_error)
}

fn atomic_write(path: &Path, content: &str, mode: u32) -> Result<(), HandError> {
    let tmp = path
        .parent()
        .ok_or(HandError::Configuration)?
        .join(format!(".briareus-{}", Uuid::new_v4()));
    let result =
        write_new_file(&tmp, content, mode).and_then(|()| fs::rename(&tmp, path).map_err(io_error));
    if tmp.exists() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("briareus-git-contract-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    async fn unavailable_executor(mode: PushExecutorMode) -> ServerPush {
        // Keep the address reserved until immediately before the probe; a
        // closed loopback port simulates a node without the optional Hand.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/internal/git/push",
            listener.local_addr().unwrap()
        );
        drop(listener);
        ServerPush::new("fixture-token".into(), endpoint, mode).unwrap()
    }

    #[test]
    fn identity_rejects_missing_or_unsafe_values() {
        assert!(valid_identity(
            "Arthur Koba",
            "123+bot[bot]@users.noreply.github.com"
        ));
        assert!(valid_identity("Автор", "commit@example.test"));
        for (name, email) in [
            ("", "valid@example.test"),
            ("Wrong <Name>", "valid@example.test"),
            ("Bad\nName", "valid@example.test"),
            ("Valid", "_private"),
            ("Valid", "@example.test"),
            ("Valid", "a@b@c"),
            ("Valid", "a b@example.test"),
        ] {
            assert!(!valid_identity(name, email));
        }
    }

    #[tokio::test]
    async fn executor_selection_is_read_only_and_respects_optional_server() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (origin, task) = executor_fixture(calls.clone()).await;
        let available = fixture_executor(&origin, "/internal/git/push", PushExecutorMode::Auto);
        assert!(available.select_server().await.unwrap());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        check_executor_routes(&origin).await;
        check_unavailable_executor().await;
        assert!(PushExecutorMode::parse("invalid").is_err());
        assert!(available.execute(json!({})).await.is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        task.abort();
    }

    async fn executor_fixture(
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let app = executor_router(calls);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (origin, task)
    }

    async fn fixture_uncertain(
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> (axum::http::StatusCode, &'static str) {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "delegated operation uncertain",
        )
    }

    fn executor_router(calls: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> axum::Router {
        use axum::{
            Router,
            http::{StatusCode, header},
            routing::{get, post},
        };
        Router::new()
            .route(
                "/internal/git/push",
                post(move || fixture_uncertain(calls.clone())),
            )
            .route("/denied", get(|| async { StatusCode::FORBIDDEN }))
            .route(
                "/wrong",
                get(|| async { (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]) }),
            )
    }

    fn fixture_executor(origin: &str, path: &str, mode: PushExecutorMode) -> ServerPush {
        ServerPush::new("fixture-token".into(), format!("{origin}{path}"), mode).unwrap()
    }

    async fn check_executor_routes(origin: &str) {
        use PushExecutorMode::{Auto, Native, Server};
        for (path, mode, expected) in [
            ("/internal/git/push", Native, Some(false)),
            ("/absent", Auto, Some(false)),
            ("/absent", Server, None),
            ("/denied", Auto, None),
            ("/wrong", Auto, None),
        ] {
            let result = fixture_executor(origin, path, mode).select_server().await;
            assert_eq!(result.ok(), expected);
        }
    }

    async fn check_unavailable_executor() {
        let fallback = unavailable_executor(PushExecutorMode::Auto).await;
        let unavailable = unavailable_executor(PushExecutorMode::Server).await;
        assert!(!fallback.select_server().await.unwrap());
        assert!(unavailable.select_server().await.is_err());
    }

    async fn assert_linked_reauthorization(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        linked: &LinkedFixture,
        credential: &Path,
    ) -> Vec<u8> {
        let before = fs::read(credential).unwrap();
        let key = format!("{}accountId", local.prefix());
        fixture_git(
            &case.target,
            &["config", "--local", &key, "retired-account"],
        )
        .await;
        let authority = reauthorization_fixture(case.remote);
        local
            .authorize(&linked.push.destination, "origin", authority)
            .await
            .unwrap();
        let current = fs::read(credential).unwrap();
        assert_ne!(current, before);
        assert_refreshed_identity(case, linked, &key).await;
        current
    }

    fn reauthorization_fixture(remote: &GitRemoteFixture) -> Authority<'_> {
        Authority {
            account_id: "another-account",
            name: "Other User",
            email: "other@example.test",
            credential: "https://oauth2:another-fixture-secret@example.test/team/repo.git",
            ..remote.authority()
        }
    }

    async fn assert_refreshed_identity(
        case: &ProviderGitFixture<'_>,
        linked: &LinkedFixture,
        key: &str,
    ) {
        let binding = optional(&linked.path, &["config", "--local", "--get", key])
            .await
            .unwrap();
        assert!(binding.is_empty());
        for path in [&case.target, &linked.path] {
            LocalGit::verify_identity(path, "Other User", "other@example.test")
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn native_git_checkout_authorize_push_lease_and_guards() {
        let temp = Temp::new();
        let fixture = GitRemoteFixture::new(&temp.0).await;
        let absent = unavailable_executor(PushExecutorMode::Auto).await;
        for provider in [Provider::GitHub, Provider::GitLab] {
            check_native_provider(&fixture, provider, &absent).await;
        }
    }

    struct GitRemoteFixture {
        root: PathBuf,
        bare: PathBuf,
        url: String,
        old: String,
    }

    async fn fixture_git(path: &Path, args: &[&str]) -> String {
        git(path, args).await.unwrap()
    }

    async fn fixture_commit(target: &Path, content: &str, message: &str) {
        fs::write(target.join("file.txt"), content).unwrap();
        fixture_git(target, &["add", "file.txt"]).await;
        fixture_git(target, &["commit", "-m", message]).await;
    }

    impl GitRemoteFixture {
        async fn new(root: &Path) -> Self {
            let bare = root.join("repo.git");
            let seed = root.join("seed");
            let url = Self::setup_fixture_origin(root, &bare, &seed).await;
            fixture_git(&seed, &["remote", "add", "origin", &url]).await;
            fixture_git(&seed, &["push", "origin", "main"]).await;
            let old = fixture_git(&bare, &["rev-parse", "refs/heads/main"]).await;
            Self {
                root: root.into(),
                bare,
                url,
                old,
            }
        }

        async fn setup_fixture_origin(root: &Path, bare: &Path, seed: &Path) -> String {
            fs::create_dir(seed).unwrap();
            fixture_git(
                root,
                &[
                    "init",
                    "--bare",
                    "--initial-branch=main",
                    bare.to_str().unwrap(),
                ],
            )
            .await;
            fixture_git(seed, &["init", "--initial-branch=main"]).await;
            fixture_git(seed, &["config", "user.name", "Fixture"]).await;
            fixture_git(seed, &["config", "user.email", "fixture@example.test"]).await;
            fixture_commit(seed, "one", "fixture").await;
            format!("file://{}", bare.display())
        }

        fn authority(&self) -> Authority<'_> {
            Authority {
                repository: "team/repo",
                account_id: "fixture",
                url: &self.url,
                accepted: vec![self.url.clone()],
                name: "Fixture",
                email: "fixture@example.test",
                credential: "https://oauth2:fixture-secret@example.test/team/repo.git",
            }
        }

        fn access(&self) -> CheckoutAccess<'_> {
            CheckoutAccess {
                url: &self.url,
                auth_scope: "",
                header: "",
                fallback_without_auth: false,
            }
        }

        fn selection<'a>(&'a self, repository: &'a str) -> PushSelection<'a> {
            PushSelection {
                account_id: "fixture",
                repository,
                expected_url: &self.url,
                refreshed: false,
            }
        }

        async fn head(&self, branch: &str) -> String {
            fixture_git(&self.bare, &["rev-parse", &format!("refs/heads/{branch}")]).await
        }

        async fn assert_missing(&self, branch: &str) {
            assert!(
                git(
                    &self.bare,
                    &["show-ref", "--verify", &format!("refs/heads/{branch}")]
                )
                .await
                .is_err()
            );
        }
    }

    struct ProviderGitFixture<'a> {
        remote: &'a GitRemoteFixture,
        input: Checkout,
        provider: Provider,
        target: PathBuf,
    }

    impl<'a> ProviderGitFixture<'a> {
        async fn checkout(
            remote: &'a GitRemoteFixture,
            local: &LocalGit<'_>,
            provider: Provider,
        ) -> Self {
            let input = fixture_checkout_input();
            let result = local.checkout(&input, remote.access()).await.unwrap();
            assert_eq!(result["path"], "projects/repo");
            assert_eq!(result["git_metadata"], true);
            assert!(local.checkout(&input, remote.access()).await.is_err());
            let target = local.destination(&input.destination).unwrap();
            Self {
                remote,
                input,
                provider,
                target,
            }
        }

        fn push(&self, branch: &str, expected: &str) -> Push {
            Push {
                account_id: "fixture".into(),
                repository: "team/repo".into(),
                destination: self.input.destination.clone(),
                branch: branch.into(),
                remote: "origin".into(),
                set_upstream: true,
                expected_remote_sha: expected.into(),
            }
        }

        fn common(&self) -> PathBuf {
            self.target.join(".git")
        }

        async fn authorize(&self, local: &LocalGit<'_>) -> Result<Value, HandError> {
            local
                .authorize(&self.input.destination, "origin", self.remote.authority())
                .await
        }

        async fn attempt_push(
            &self,
            local: &LocalGit<'_>,
            branch: &str,
            expected: &str,
        ) -> Result<PushResult, HandError> {
            local
                .push(
                    &self.push(branch, expected),
                    self.remote.selection("team/repo"),
                )
                .await
        }

        async fn assert_snapshot(mut self, local: &LocalGit<'_>) {
            self.input.mode = "snapshot".into();
            self.input.destination = "snapshots/repo".into();
            let result = local
                .checkout(&self.input, self.remote.access())
                .await
                .unwrap();
            assert_eq!(result["git_metadata"], false);
            assert!(
                !local
                    .destination(&self.input.destination)
                    .unwrap()
                    .join(".git")
                    .exists()
            );
        }
    }

    fn fixture_checkout_input() -> Checkout {
        Checkout {
            account_id: "fixture".into(),
            repository: "team/repo".into(),
            destination: "projects/repo".into(),
            mode: "git".into(),
            reference: "main".into(),
            overwrite: false,
        }
    }

    struct FixtureHooks {
        original: String,
        hook: PathBuf,
        backup: PathBuf,
        credential: PathBuf,
        wrapper: Vec<u8>,
    }

    fn install_fixture_hook(hook: &Path, marker: &str) -> String {
        let script = format!(
            r#"#!/bin/sh
{}
# This is a project-owned composite, NOT a standalone Briareus guard.
set -eu
common=$(git rev-parse --path-format=absolute --git-common-dir)
printf '%s\n' "$@" > "$common/project-argv"
cat > "$common/project-stdin"
test ! -f "$common/deny-project"
"#,
            marker
        );
        fs::write(hook, &script).unwrap();
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    async fn stale_identity(target: &Path) {
        for (key, value) in [
            ("user.name", "Old identity"),
            ("user.email", "old@example.test"),
            ("author.name", "Stale author"),
            ("author.email", "stale-author@example.test"),
            ("committer.name", "Stale committer"),
            ("committer.email", "stale-committer@example.test"),
            ("author.name", "Duplicate author"),
        ] {
            fixture_git(target, &["config", "--local", "--add", key, value]).await;
        }
    }

    async fn check_fixture_identity(target: &Path, auth: Value) {
        assert_eq!(auth["authorized"], true);
        assert_eq!(
            auth["git_identity"],
            json!({"name":"Fixture","email":"fixture@example.test","author_verified":true,"committer_verified":true,"scope":"common_git_directory"})
        );
        let name = fixture_git(target, &["config", "--local", "--get-all", "author.name"]).await;
        assert_eq!(name, "Fixture");
        let use_only = fixture_git(
            target,
            &["config", "--local", "--get", "user.useConfigOnly"],
        )
        .await;
        assert_eq!(use_only, "true");
        assert!(!auth.to_string().contains("fixture-secret"));
    }

    fn file_mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    async fn authorize_fixture(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
    ) -> FixtureHooks {
        let hook = case.common().join("hooks/pre-push");
        let original = install_fixture_hook(&hook, local.marker());
        let (outside, credential) = setup_fixture_credential(case, local);
        stale_identity(&case.target).await;
        let auth = case.authorize(local).await.unwrap();
        check_fixture_identity(&case.target, auth).await;
        check_fixture_permissions(&hook, &outside, &credential);
        let backup = case.common().join("hooks/pre-push.briareus-project");
        let paths = HookFiles {
            hook,
            backup,
            credential,
        };
        check_fixture_refresh(case, local, original, paths).await
    }

    fn setup_fixture_credential(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
    ) -> (PathBuf, PathBuf) {
        let outside = case.remote.root.join("protected-outside");
        fs::write(&outside, "unchanged").unwrap();
        let credential = case.common().join(local.credential_file());
        symlink(&outside, &credential).unwrap();
        (outside, credential)
    }

    fn check_fixture_permissions(hook: &Path, outside: &Path, credential: &Path) {
        assert_eq!(fs::read_to_string(outside).unwrap(), "unchanged");
        assert_eq!(file_mode(credential), 0o600);
        assert_eq!(file_mode(hook), 0o700);
        assert!(!credential.is_symlink());
        assert!(
            fs::read_to_string(credential)
                .unwrap()
                .contains("fixture-secret")
        );
    }

    struct HookFiles {
        hook: PathBuf,
        backup: PathBuf,
        credential: PathBuf,
    }

    async fn check_fixture_refresh(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        original: String,
        paths: HookFiles,
    ) -> FixtureHooks {
        let HookFiles {
            hook,
            backup,
            credential,
        } = paths;
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        assert_eq!(file_mode(&backup), 0o755);
        let wrapper = fs::read(&hook).unwrap();
        case.authorize(local).await.unwrap();
        assert_eq!(fs::read(&hook).unwrap(), wrapper);
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        FixtureHooks {
            original,
            hook,
            backup,
            credential,
            wrapper,
        }
    }

    fn checked_push_value(result: PushResult) -> Value {
        let PushResult::Done(value) = result else {
            panic!("unexpected refresh")
        };
        value
    }

    async fn check_initial_push(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        branch: &str,
    ) -> String {
        fixture_commit(&case.target, case.provider.id(), "fixture change").await;
        assert_fixture_commit_identity(&case.target).await;
        let wrong = local
            .push(
                &case.push("main", ""),
                case.remote.selection("another/repo"),
            )
            .await;
        assert!(wrong.is_err());
        assert!(case.attempt_push(local, "Release", "").await.is_err());
        let result = checked_push_value(case.attempt_push(local, branch, "").await.unwrap());
        assert_eq!(result["pushed"], true);
        assert_eq!(result["execution_backend"], "native");
        assert!(!result.to_string().contains("fixture-secret"));
        assert_eq!(result["head"], case.remote.head(branch).await);
        assert_eq!(case.remote.old, case.remote.head("main").await);
        result["head"].as_str().unwrap().into()
    }

    async fn assert_fixture_commit_identity(target: &Path) {
        let identities =
            fixture_git(target, &["show", "-s", "--format=%an|%ae|%cn|%ce", "HEAD"]).await;
        assert_eq!(
            identities,
            "Fixture|fixture@example.test|Fixture|fixture@example.test"
        );
    }

    async fn check_push_lease(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        branch: &str,
        current: &str,
    ) {
        if case.provider != Provider::GitLab {
            return;
        }
        fixture_commit(&case.target, "next", "lease fixture").await;
        assert!(
            case.attempt_push(local, branch, &"0".repeat(40))
                .await
                .is_err()
        );
        assert_eq!(current, case.remote.head(branch).await);
        let leased = checked_push_value(case.attempt_push(local, branch, current).await.unwrap());
        assert_eq!(leased["force_with_lease"], true);
        assert_eq!(leased["expected_remote_sha"], current);
        assert_ne!(leased["head"], current);
    }

    async fn check_uncertain_push(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        reserved: &BTreeSet<String>,
    ) {
        let (endpoint, task) = unavailable_push_fixture().await;
        let online =
            ServerPush::new("fixture-token".into(), endpoint, PushExecutorMode::Auto).unwrap();
        let delegated = LocalGit::new(&local.root, case.provider, reserved)
            .unwrap()
            .with_server_push(Some(&online));
        let uncertain = format!("uncertain-{}", case.provider.id());
        assert!(case.attempt_push(&delegated, &uncertain, "").await.is_err());
        case.remote.assert_missing(&uncertain).await;
        task.abort();
    }

    async fn unavailable_push_fixture() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/internal/git/push",
            listener.local_addr().unwrap()
        );
        let app = axum::Router::new().route(
            "/internal/git/push",
            axum::routing::post(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (endpoint, task)
    }

    async fn check_ordinary_guard(case: &ProviderGitFixture<'_>, branch: &str) {
        let common = case.common();
        assert!(
            fs::read_to_string(common.join("project-stdin"))
                .unwrap()
                .contains(&format!("refs/heads/{branch}"))
        );
        assert_eq!(
            fs::read_to_string(common.join("project-argv")).unwrap(),
            format!("origin\n{}\n", case.remote.url)
        );
        assert!(ordinary_reserved_push(&case.target).await.is_err());
    }

    async fn ordinary_reserved_push(path: &Path) -> Result<String, GitFailure> {
        command(
            path,
            &["push", "origin", "HEAD:refs/heads/release"],
            None,
            30,
        )
        .await
    }

    async fn check_project_denial(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        hooks: &FixtureHooks,
    ) {
        case.authorize(local).await.unwrap();
        assert_eq!(fs::read_to_string(&hooks.backup).unwrap(), hooks.original);
        let deny = case.common().join("deny-project");
        fs::write(&deny, "").unwrap();
        let branch = format!("denied-{}", case.provider.id());
        assert!(case.attempt_push(local, &branch, "").await.is_err());
        case.remote.assert_missing(&branch).await;
        fs::remove_file(deny).unwrap();
    }

    struct LinkedFixture {
        push: Push,
        path: PathBuf,
    }

    async fn setup_linked_fixture(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
    ) -> LinkedFixture {
        let linked = format!("linked-{}", case.provider.id());
        let path = case.target.join(".worktrees").join(&linked);
        fixture_git(
            &case.target,
            &["worktree", "add", "-b", &linked, path.to_str().unwrap()],
        )
        .await;
        let mut push = case.push(&linked, "");
        push.destination = format!("{}/.worktrees/{linked}", case.input.destination);
        local
            .authorize(&push.destination, "origin", case.remote.authority())
            .await
            .unwrap();
        LinkedFixture { push, path }
    }

    async fn check_linked_override(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        linked: &LinkedFixture,
        hooks: &FixtureHooks,
    ) {
        let prior = assert_linked_reauthorization(case, local, linked, &hooks.credential).await;
        check_conflicting_linked_identity(case, local, linked, hooks, &prior).await;
        local
            .authorize(&linked.push.destination, "origin", case.remote.authority())
            .await
            .unwrap();
        let result = local
            .push(&linked.push, case.remote.selection("team/repo"))
            .await
            .unwrap();
        assert!(matches!(result, PushResult::Done(_)));
        assert_eq!(fs::read_to_string(&hooks.backup).unwrap(), hooks.original);
    }

    async fn check_conflicting_linked_identity(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        linked: &LinkedFixture,
        hooks: &FixtureHooks,
        prior: &[u8],
    ) {
        set_conflicting_linked_identity(&case.target, &linked.path).await;
        assert!(
            local
                .authorize(&linked.push.destination, "origin", case.remote.authority())
                .await
                .is_err()
        );
        assert_eq!(fs::read(&hooks.credential).unwrap(), prior);
        fixture_git(
            &linked.path,
            &["config", "--worktree", "--unset", "author.name"],
        )
        .await;
    }

    async fn set_conflicting_linked_identity(target: &Path, linked: &Path) {
        fixture_git(
            target,
            &["config", "--local", "extensions.worktreeConfig", "true"],
        )
        .await;
        fixture_git(
            linked,
            &["config", "--worktree", "author.name", "Worktree Override"],
        )
        .await;
    }

    async fn check_custom_hooks(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        unreserved: &LocalGit<'_>,
        hooks: &FixtureHooks,
    ) {
        fixture_git(&case.target, &["config", "core.hooksPath", "custom-hooks"]).await;
        assert!(case.authorize(unreserved).await.is_err());
        assert_eq!(fs::read(&hooks.hook).unwrap(), hooks.wrapper);
        let custom = case.target.join("custom-hooks");
        fs::create_dir(&custom).unwrap();
        let custom_hook = custom.join("pre-push");
        fs::write(&custom_hook, &hooks.original).unwrap();
        fs::set_permissions(&custom_hook, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(case.authorize(local).await.is_err());
        case.authorize(unreserved).await.unwrap();
        let branch = format!("custom-{}", case.provider.id());
        let result = case.attempt_push(unreserved, &branch, "").await.unwrap();
        assert!(matches!(result, PushResult::Done(_)));
        assert_eq!(fs::read_to_string(custom_hook).unwrap(), hooks.original);
        fixture_git(&case.target, &["config", "--unset", "core.hooksPath"]).await;
    }

    async fn check_remote_guards(
        case: &ProviderGitFixture<'_>,
        local: &LocalGit<'_>,
        branch: &str,
    ) {
        fixture_git(
            &case.target,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://example.test/unrelated.git",
            ],
        )
        .await;
        assert!(case.attempt_push(local, branch, "").await.is_err());
        assert!(case.authorize(local).await.is_err());
        assert!(local.destination("../outside").is_err());
        assert!(local.destination("/tmp/absolute").is_err());
    }

    fn fixture_local_git<'a>(
        remote: &GitRemoteFixture,
        provider: Provider,
        reserved: &'a BTreeSet<String>,
        executor: &'a ServerPush,
    ) -> LocalGit<'a> {
        LocalGit::new(&remote.root.join(provider.id()), provider, reserved)
            .unwrap()
            .with_server_push(Some(executor))
    }

    async fn check_native_provider(
        remote: &GitRemoteFixture,
        provider: Provider,
        absent: &ServerPush,
    ) {
        let reserved = BTreeSet::from(["release".into()]);
        let local = fixture_local_git(remote, provider, &reserved, absent);
        let case = ProviderGitFixture::checkout(remote, &local, provider).await;
        let hooks = authorize_fixture(&case, &local).await;
        let branch = format!("test-{}", provider.id());
        let head = check_initial_push(&case, &local, &branch).await;
        check_push_lease(&case, &local, &branch, &head).await;
        check_uncertain_push(&case, &local, &reserved).await;
        check_ordinary_guard(&case, &branch).await;
        let empty = BTreeSet::new();
        let unreserved = fixture_local_git(remote, provider, &empty, absent);
        check_project_denial(&case, &unreserved, &hooks).await;
        let linked = setup_linked_fixture(&case, &unreserved).await;
        check_linked_override(&case, &unreserved, &linked, &hooks).await;
        check_custom_hooks(&case, &local, &unreserved, &hooks).await;
        check_remote_guards(&case, &local, &branch).await;
        case.assert_snapshot(&local).await;
    }
}
