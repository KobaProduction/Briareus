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
        fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, HandError> {
            serde_json::from_value(v).map_err(|_| invalid("invalid local Git arguments"))
        }
        Ok(match (name, provider) {
            ("checkout_repository", _) => Self::Checkout(parse(args)?),
            ("authorize_local_git", _) => Self::Authorize(parse(args)?),
            ("push_local_git", Provider::GitHub) => {
                let v: GitHubPush = parse(args)?;
                Self::Push(Push {
                    account_id: v.account_id,
                    repository: v.repository,
                    destination: v.destination,
                    branch: v.branch,
                    remote: v.remote,
                    set_upstream: v.set_upstream,
                    expected_remote_sha: String::new(),
                })
            }
            ("push_local_git", Provider::GitLab) => {
                let v: GitLabPush = parse(args)?;
                Self::Push(Push {
                    account_id: v.account_id,
                    repository: v.repository,
                    destination: v.destination,
                    branch: v.branch,
                    remote: v.remote,
                    set_upstream: v.set_upstream,
                    expected_remote_sha: v.expected_remote_sha,
                })
            }
            _ => return Err(invalid("unknown local Git tool")),
        })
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
        let auth = [
            "fatal: authentication failed",
            "fatal: could not read username",
            "fatal: could not read password",
            "http basic: access denied",
            "invalid username or token",
        ]
        .iter()
        .any(|s| detail.contains(s));
        // Hook/provider stderr is arbitrary and can contain credentials. Only
        // emit known, static diagnostic categories, never verbatim hook output.
        let reason = if detail.contains("pre-push: uv is required") {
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
        };
        Self {
            auth: auth && !reason.starts_with("pre-push") && !reason.starts_with("hook"),
            code,
            reason,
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
async fn command(
    target: &Path,
    args: &[&str],
    auth: Option<(&str, &str)>,
    seconds: u64,
) -> Result<String, GitFailure> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(target)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Project hooks are repository code. Do not inherit provider/Panel/Valkey
    // service secrets or ambient Git configuration from the Hand process.
    cmd.env_clear();
    for name in [
        "PATH",
        "HOME",
        "LANG",
        "TERM",
        "TZ",
        "TMPDIR",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("LC_ALL", "C");
    if let Some((scope, header)) = auth {
        cmd.env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", format!("http.{scope}.extraheader"))
            .env("GIT_CONFIG_VALUE_0", header)
            .env("GIT_CONFIG_KEY_1", "http.followRedirects")
            .env("GIT_CONFIG_VALUE_1", "false");
    }
    let r = tokio::time::timeout(Duration::from_secs(seconds), cmd.output())
        .await
        .map_err(|_| GitFailure::failure("command timed out; verify remote state before retrying"))?
        .map_err(|_| GitFailure::failure("command could not start or be collected"))?;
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
pub fn clone_url(base: &str, repository: &str) -> Result<String, HandError> {
    let mut url = reqwest::Url::parse(base).map_err(|_| HandError::Configuration)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(HandError::Configuration);
    }
    let repo = repository.trim().trim_matches('/');
    let mut path = url
        .path_segments_mut()
        .map_err(|_| HandError::Configuration)?;
    path.pop_if_empty();
    let mut parts = repo.split('/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "" | "." | "..")
            || part.contains('\\')
            || part.chars().any(char::is_control)
        {
            return Err(invalid("invalid repository path"));
        }
        if parts.peek().is_none() {
            path.push(&format!("{part}.git"));
        } else {
            path.push(part);
        }
    }
    drop(path);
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
        let unavailable = match response {
            Ok(response)
                if response.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED
                    && response
                        .headers()
                        .get_all(reqwest::header::ALLOW)
                        .iter()
                        .any(|header| {
                            header.to_str().is_ok_and(|value| {
                                value.split(',').any(|method| method.trim() == "POST")
                            })
                        }) =>
            {
                return Ok(true);
            }
            Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => true,
            Err(error) if error.is_connect() || error.is_timeout() => true,
            _ => false,
        };
        if unavailable && self.mode == PushExecutorMode::Auto {
            Ok(false)
        } else if unavailable {
            Err(GitFailure::failure(
                "configured Server Git executor is unavailable; no push attempted",
            ))
        } else {
            Err(GitFailure::failure(
                "Server Git executor capability could not be verified; no push attempted",
            ))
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
        let result: Value = response.json().await.map_err(|_| {
            GitFailure::failure("Server returned an invalid push response; verify remote state")
        })?;
        let code = result["exit_code"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok());
        let kind = result["kind"].as_str().unwrap_or("");
        if kind == "ok" && code == Some(0) {
            return Ok(());
        }
        let reason = match kind {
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
        };
        Err(GitFailure {
            auth: kind == "auth",
            code,
            reason,
        })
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
        if normalized.is_empty()
            || normalized.starts_with('/')
            || normalized.as_bytes().get(1) == Some(&b':')
        {
            return Err(invalid("destination must be relative to SERVER_MOUNT_PATH"));
        }
        let mut path = self.root.clone();
        for part in Path::new(&normalized).components() {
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
        if path == self.root {
            return Err(invalid("operation on mount root is forbidden"));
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
        v: &Checkout,
        access: CheckoutAccess<'_>,
    ) -> Result<Value, HandError> {
        let mode = v.mode.trim().to_lowercase();
        if !matches!(mode.as_str(), "snapshot" | "git") {
            return Err(invalid("mode must be snapshot or git"));
        }
        let target = self.destination(&v.destination)?;
        if mode == "git" {
            let name = v
                .repository
                .trim()
                .trim_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_lowercase();
            if name.is_empty() || self.relative(&target)? != format!("projects/{name}") {
                return Err(invalid(
                    "Git checkout must use canonical destination projects/<repository-name-lowercase>",
                ));
            }
        }
        if target.exists() && !v.overwrite {
            return Err(invalid("destination already exists"));
        }
        let parent = target.parent().ok_or(HandError::Configuration)?;
        fs::create_dir_all(parent).map_err(io_error)?;
        let stage = parent.join(format!(".checkout-{}", Uuid::new_v4()));
        let stage_s = stage.to_str().ok_or(HandError::Configuration)?;
        let mut args = vec!["clone"];
        if mode == "snapshot" {
            args.extend(["--depth", "1", "--no-tags"]);
        }
        if !v.reference.is_empty() {
            args.extend(["--branch", v.reference.as_str()]);
        }
        args.extend(["--", access.url, stage_s]);
        let auth = (!access.header.is_empty()).then_some((access.auth_scope, access.header));
        let mut auth_mode = if auth.is_some() {
            "authenticated"
        } else {
            "anonymous"
        };
        let mut result = command(parent, &args, auth, 300).await;
        if result.as_ref().is_err_and(|e| e.auth) && auth.is_some() && access.fallback_without_auth
        {
            if stage.exists() {
                fs::remove_dir_all(&stage).map_err(io_error)?;
            }
            result = command(parent, &args, None, 300).await;
            auth_mode = "anonymous_fallback";
        }
        if let Err(e) = result {
            if stage.exists() {
                let _ = fs::remove_dir_all(&stage);
            }
            return Err(e.error());
        }
        // Stage before replacing an explicitly authorized destination.
        let finish = (|| -> Result<(), HandError> {
            if mode == "snapshot" {
                fs::remove_dir_all(stage.join(".git")).map_err(io_error)?;
            }
            if target.exists() {
                if !v.overwrite {
                    return Err(invalid("destination appeared during checkout"));
                }
                let backup = parent.join(format!(".checkout-replaced-{}", Uuid::new_v4()));
                fs::rename(&target, &backup).map_err(io_error)?;
                if let Err(e) = fs::rename(&stage, &target) {
                    fs::rename(&backup, &target).map_err(io_error)?;
                    return Err(io_error(e));
                }
                if backup.is_dir() {
                    fs::remove_dir_all(backup).map_err(io_error)?;
                } else {
                    fs::remove_file(backup).map_err(io_error)?;
                }
            } else {
                fs::rename(&stage, &target).map_err(io_error)?;
            }
            Ok(())
        })();
        if stage.exists() {
            let _ = fs::remove_dir_all(&stage);
        }
        finish?;
        let relative = self.relative(&target)?;
        let mut result = json!({"path":relative,"mode":mode,"ref":v.reference,"git_metadata":mode=="git","auth_mode":auth_mode});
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
        let common = PathBuf::from(
            git(
                target,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .await?,
        );
        let worktree = PathBuf::from(git(target, &["rev-parse", "--absolute-git-dir"]).await?);
        let safe = |p: &Path| {
            p.starts_with(&self.root)
                && p.is_dir()
                && p.canonicalize().is_ok_and(|resolved| resolved == p)
        };
        if Path::new(&top) != target
            || !safe(&common)
            || !safe(&worktree)
            || common.file_name().and_then(|n| n.to_str()) != Some(".git")
            || !common
                .parent()
                .is_some_and(|parent| target.starts_with(parent))
            || (worktree != common && !worktree.starts_with(common.join("worktrees")))
        {
            return Err(invalid(
                "Git common directory is not an owned workspace checkout",
            ));
        }
        Ok(common)
    }

    /// Return the effective pre-push hook and whether Briareus owns its wrapper.
    /// A project-owned custom hooksPath is safe only when no extra reserved
    /// branch guard is required. Never rewrite a tracked project hook directory.
    async fn hook(&self, target: &Path, common: &Path) -> Result<(PathBuf, bool), HandError> {
        let default = common.join("hooks");
        let hooks = optional(target, &["config", "--get", "core.hooksPath"]).await?;
        let (parent, managed) = if hooks.is_empty() {
            (default.clone(), true)
        } else {
            let path = target.join(hooks);
            if path == default && !path.is_symlink() {
                (default.clone(), true)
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
        };
        let hook = parent.join("pre-push");
        let mut paths = vec![parent.clone(), hook.clone()];
        if managed {
            paths.extend([
                parent.join("pre-push.briareus-project"),
                parent.join("pre-push.briareus-guard"),
            ]);
        }
        for path in &paths {
            match fs::symlink_metadata(path) {
                Ok(meta)
                    if meta.file_type().is_symlink()
                        || (path != &parent && !meta.is_file())
                        || (path == &parent && !meta.is_dir()) =>
                {
                    return Err(invalid("refusing unsafe Git hook path"));
                }
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(io_error(e)),
            }
        }
        if !managed && hook.exists() {
            use std::os::unix::fs::PermissionsExt;
            if fs::metadata(&hook).map_err(io_error)?.permissions().mode() & 0o111 == 0 {
                return Err(invalid(
                    "existing project pre-push hook is not executable; explicit integration required",
                ));
            }
        }
        Ok((hook, managed))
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
        format!(
            r#"#!/bin/sh
# briareus-managed-pre-push-wrapper-v1
set -eu
dir=$(dirname "$0")
guard="$dir/pre-push.briareus-guard"
project="$dir/pre-push.briareus-project"
if [ ! -f "$guard" ] || [ -L "$guard" ] || [ ! -x "$guard" ]; then
  echo 'pre-push: Briareus guard missing or unsafe' >&2
  exit 1
fi
umask 077
input=$(mktemp)
trap 'rm -f "$input"' EXIT
trap 'exit 1' HUP INT TERM
cat > "$input"
"$guard" "$@" < "$input" || {{ echo "pre-push: Briareus guard denied push" >&2; exit 1; }}
{project_check}"#
        )
    }

    fn install_hook(&self, hook: &Path) -> Result<(), HandError> {
        use std::os::unix::fs::PermissionsExt;
        let parent = hook.parent().ok_or(HandError::Configuration)?;
        fs::create_dir_all(parent).map_err(io_error)?;
        let project = parent.join("pre-push.briareus-project");
        let guard = parent.join("pre-push.briareus-guard");
        let mut has_project = project.exists();
        let mut current_wrapper = false;
        if hook.exists() {
            let bytes = fs::read(hook).map_err(io_error)?;
            let wrapper = Self::wrapper(has_project);
            let known_wrapper = bytes == wrapper.as_bytes();
            current_wrapper = known_wrapper
                && fs::metadata(hook).map_err(io_error)?.permissions().mode() & 0o111 != 0;
            let known_guard = std::str::from_utf8(&bytes).is_ok_and(|s| self.is_legacy_guard(s));
            if !known_wrapper && !known_guard {
                if has_project || guard.exists() {
                    return Err(invalid(
                        "existing Briareus hook composition changed; refusing to overwrite project checks",
                    ));
                }
                if fs::metadata(hook).map_err(io_error)?.permissions().mode() & 0o111 == 0 {
                    return Err(invalid(
                        "existing project pre-push hook is not executable; explicit integration required",
                    ));
                }
                // Hard link preserves original bytes/mode without a window with no active hook.
                fs::hard_link(hook, &project).map_err(io_error)?;
                has_project = true;
            } else if known_guard && has_project {
                return Err(invalid(
                    "ambiguous legacy Git hook backup; existing checks left unchanged",
                ));
            }
        } else if has_project || guard.exists() {
            return Err(invalid(
                "incomplete Git hook composition; existing checks left unchanged",
            ));
        }
        let guard_content = self.guard();
        if !fs::read_to_string(&guard).is_ok_and(|s| s == guard_content)
            || !fs::metadata(&guard).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        {
            atomic_write(&guard, &guard_content, 0o700)?;
        }
        if !current_wrapper {
            atomic_write(hook, &Self::wrapper(has_project), 0o700)?;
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
        if optional(
            target,
            &[
                "config",
                "--local",
                "--bool",
                "--get",
                "extensions.worktreeConfig",
            ],
        )
        .await?
            == "true"
        {
            let overrides = optional(target, &["config", "--worktree", "--name-only", "--get-regexp", r"^(user\.(name|email|useconfigonly)|author\.(name|email)|committer\.(name|email)|credential\.(helper|usehttppath)|koba\.(github|gitlab)\.)"]).await?;
            if !overrides.is_empty() {
                return Err(invalid(
                    "worktree-specific Git identity or credential overrides conflict with shared authorization; reconcile those settings before authorizing",
                ));
            }
        }
        Ok(())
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
        a: Authority<'_>,
    ) -> Result<Value, HandError> {
        let target = self.checkout_path(destination)?;
        let remote = remote_name(remote)?;
        self.check_remote(&target, remote, &a.accepted).await?;
        let common = self.common_git_dir(&target).await?;
        let _authorization = AUTHORIZE_LOCK.lock().await;
        self.check_remote(&target, remote, &a.accepted).await?;
        let (hook, managed) = self.hook(&target, &common).await?;
        let push_url = optional(
            &target,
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
        self.identity_preflight(&target).await?;
        let prefix = self.prefix();
        let credential = common.join(self.credential_file());
        fs::create_dir_all(hook.parent().ok_or(HandError::Configuration)?).map_err(io_error)?;
        if managed {
            self.install_hook(&hook)?;
        }
        Self::config(&target, &format!("{prefix}transportAuthorized"), "false").await?;
        atomic_write(&credential, &format!("{}\n", a.credential), 0o600)?;
        let helper = format!(
            "store --file={}",
            shell_quote(credential.to_str().ok_or(HandError::Configuration)?)
        );
        for (k, v) in [
            ("user.name".into(), a.name),
            ("user.email".into(), a.email),
            ("author.name".into(), a.name),
            ("author.email".into(), a.email),
            ("committer.name".into(), a.name),
            ("committer.email".into(), a.email),
            ("user.useConfigOnly".into(), "true"),
            (format!("remote.{remote}.url"), a.url),
            ("credential.helper".into(), helper.as_str()),
            ("credential.useHttpPath".into(), "true"),
            (format!("{prefix}{}", self.resource_key()), a.repository),
        ] {
            Self::config(&target, &k, v).await?;
        }
        // Retire the obsolete account UUID pin from existing checkouts.
        // Provider selection is verified afresh by the owning Hand.
        let old_account_key = format!("{prefix}accountId");
        if !optional(&target, &["config", "--local", "--get", &old_account_key])
            .await?
            .is_empty()
        {
            git(
                &target,
                &["config", "--local", "--unset-all", &old_account_key],
            )
            .await?;
        }
        self.check_remote(&target, remote, &[a.url.to_owned()])
            .await?;
        Self::verify_identity(&target, a.name, a.email).await?;
        Self::config(&target, &format!("{prefix}transportAuthorized"), "true").await?;
        let branch = git(&target, &["branch", "--show-current"]).await?;
        let mut result = json!({"authorized":true,"workspace":self.relative(&target)?,"remote":remote,"remote_url":a.url,"branch":branch,"account_id":a.account_id,"credential_storage":"git_credential_store","credential_file":format!(".git/{}",self.credential_file()),"push_mode":"ordinary_git"});
        result[self.resource_key()] = json!(a.repository);
        result["git_identity"] = json!({"name":a.name,"email":a.email,"author_verified":true,"committer_verified":true,"scope":"common_git_directory"});
        Ok(result)
    }
    pub async fn push(
        &self,
        v: &Push,
        account_id: &str,
        repository: &str,
        expected: &str,
        refreshed: bool,
    ) -> Result<PushResult, HandError> {
        let target = self.checkout_path(&v.destination)?;
        let remote = remote_name(&v.remote)?;
        let prefix = self.prefix();
        for (key, value) in [
            (self.resource_key(), repository),
            ("transportAuthorized", "true"),
        ] {
            if optional(
                &target,
                &["config", "--local", "--get", &format!("{prefix}{key}")],
            )
            .await?
                != value
            {
                return Err(invalid(
                    "workspace is not authorized for this account/repository; call authorize_local_git first",
                ));
            }
        }
        self.check_remote(&target, remote, &[expected.into()])
            .await?;
        let current = if v.branch.trim().is_empty() {
            git(&target, &["branch", "--show-current"]).await?
        } else {
            v.branch.trim().into()
        };
        let branch = require_branch(&current, self.reserved)?;
        git(&target, &["check-ref-format", "--branch", branch]).await?;
        let sha = v.expected_remote_sha.trim().to_lowercase();
        if !sha.is_empty() && (sha.len() != 40 || !sha.bytes().all(|c| c.is_ascii_hexdigit())) {
            return Err(invalid(
                "expected_remote_sha must be a 40-character hexadecimal commit SHA",
            ));
        }
        let common = self.common_git_dir(&target).await?;
        let (hook, managed) = self.hook(&target, &common).await?;
        if managed {
            self.install_hook(&hook)?;
        }
        let mut args = vec!["push", "--porcelain"];
        if v.set_upstream {
            args.push("--set-upstream");
        }
        let lease = format!("--force-with-lease=refs/heads/{branch}:{sha}");
        if !sha.is_empty() {
            args.push(&lease);
        }
        let refspec = format!("HEAD:refs/heads/{branch}");
        args.extend(["--", remote, &refspec]);
        let head = git(&target, &["rev-parse", "HEAD"]).await?;
        let selected = match self.server_push {
            Some(server) if server.select_server().await.map_err(GitFailure::error)? => {
                Some(server)
            }
            _ => None,
        };
        let pushed = if let Some(server) = selected {
            server
                .execute(json!({
                    "destination": self.relative(&target)?,
                    "provider": self.provider.id(),
                    "account_id": account_id,
                    "repository": repository,
                    "remote": remote,
                    "expected_url": expected,
                    "branch": branch,
                    "expected_head": head,
                    "hook_mode": if managed { "managed" } else { "project" },
                    "expected_hook_sha256": if hook.exists() { hook_digest(&fs::read(&hook).map_err(io_error)?) } else { String::new() },
                    "expected_guard_sha256": if managed { hook_digest(&fs::read(common.join("hooks/pre-push.briareus-guard")).map_err(io_error)?) } else { String::new() },
                    "expected_remote_sha": sha,
                    "set_upstream": v.set_upstream
                }))
                .await
        } else {
            match command(&target, &args, None, 600).await {
                Ok(_) => {
                    let refname = format!("refs/heads/{branch}");
                    match command(
                        &target,
                        &["ls-remote", "--refs", "--", remote, &refname],
                        None,
                        30,
                    )
                    .await
                    {
                        Ok(observed) if observed == format!("{head}\t{refname}") => Ok(()),
                        _ => Err(GitFailure::failure(
                            "could not verify remote ref after native push; verify remote state before retrying",
                        )),
                    }
                }
                Err(error) => Err(error),
            }
        };
        match pushed {
            Ok(()) => (),
            Err(e) if e.auth && !refreshed => return Ok(PushResult::RefreshRequired),
            Err(e) => return Err(e.error()),
        }
        let mut result = json!({"pushed":true,"credential_refreshed":refreshed,"workspace":self.relative(&target)?,"remote":remote,"branch":branch,"head":head,"account_id":account_id,"git_output":"Git push completed","execution_backend":if selected.is_some() {"server"} else {"native"}});
        result[self.resource_key()] = json!(repository);
        if self.provider == Provider::GitHub {
            result["credential_storage"] = json!("none");
        } else {
            result["force_with_lease"] = json!(!sha.is_empty());
            result["expected_remote_sha"] = json!((!sha.is_empty()).then_some(sha));
        }
        Ok(PushResult::Done(result))
    }
}
fn hook_digest(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn atomic_write(path: &Path, content: &str, mode: u32) -> Result<(), HandError> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path
        .parent()
        .ok_or(HandError::Configuration)?
        .join(format!(".briareus-{}", Uuid::new_v4()));
    let result = (|| -> Result<(), HandError> {
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .open(&tmp)
            .map_err(io_error)?;
        f.write_all(content.as_bytes()).map_err(io_error)?;
        f.sync_all().map_err(io_error)?;
        fs::rename(&tmp, path).map_err(io_error)
    })();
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
        use axum::{
            Router,
            http::{StatusCode, header},
            routing::{get, post},
        };
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let writes = calls.clone();
        let app = Router::new()
            .route(
                "/internal/git/push",
                post(move || {
                    let writes = writes.clone();
                    async move {
                        writes.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            "delegated operation uncertain",
                        )
                    }
                }),
            )
            .route("/denied", get(|| async { StatusCode::FORBIDDEN }))
            .route(
                "/wrong",
                get(|| async { (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let executor = |path: &str, mode| {
            ServerPush::new("fixture-token".into(), format!("{origin}{path}"), mode).unwrap()
        };
        let available = executor("/internal/git/push", PushExecutorMode::Auto);
        assert!(available.select_server().await.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(
            !executor("/internal/git/push", PushExecutorMode::Native)
                .select_server()
                .await
                .unwrap()
        );
        assert!(
            !executor("/absent", PushExecutorMode::Auto)
                .select_server()
                .await
                .unwrap()
        );
        assert!(
            executor("/absent", PushExecutorMode::Server)
                .select_server()
                .await
                .is_err()
        );
        assert!(
            executor("/denied", PushExecutorMode::Auto)
                .select_server()
                .await
                .is_err()
        );
        assert!(
            executor("/wrong", PushExecutorMode::Auto)
                .select_server()
                .await
                .is_err()
        );
        assert!(
            !unavailable_executor(PushExecutorMode::Auto)
                .await
                .select_server()
                .await
                .unwrap()
        );
        assert!(
            unavailable_executor(PushExecutorMode::Server)
                .await
                .select_server()
                .await
                .is_err()
        );
        assert!(PushExecutorMode::parse("invalid").is_err());
        assert!(available.execute(json!({})).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        task.abort();
    }

    async fn assert_linked_reauthorization(
        local: &LocalGit<'_>,
        linked_destination: &str,
        target: &Path,
        linked_path: &Path,
        credential_path: &Path,
        authority: Authority<'_>,
    ) -> Vec<u8> {
        let before = fs::read(credential_path).unwrap();
        // Simulate a persisted UUID from an older MCP connection.
        let old_account_key = format!("{}accountId", local.prefix());
        git(
            target,
            &["config", "--local", &old_account_key, "retired-account"],
        )
        .await
        .unwrap();
        local
            .authorize(
                linked_destination,
                "origin",
                Authority {
                    account_id: "another-account",
                    name: "Other User",
                    email: "other@example.test",
                    credential: "https://oauth2:another-fixture-secret@example.test/team/repo.git",
                    ..authority
                },
            )
            .await
            .unwrap();
        assert_ne!(fs::read(credential_path).unwrap(), before);
        assert_eq!(
            optional(
                linked_path,
                &["config", "--local", "--get", &old_account_key]
            )
            .await
            .unwrap(),
            ""
        );
        LocalGit::verify_identity(target, "Other User", "other@example.test")
            .await
            .unwrap();
        LocalGit::verify_identity(linked_path, "Other User", "other@example.test")
            .await
            .unwrap();
        fs::read(credential_path).unwrap()
    }

    #[tokio::test]
    async fn native_git_checkout_authorize_push_lease_and_guards() {
        let temp = Temp::new();
        let bare = temp.0.join("repo.git");
        let seed = temp.0.join("seed");
        fs::create_dir(&seed).unwrap();
        git(
            &temp.0,
            &[
                "init",
                "--bare",
                "--initial-branch=main",
                bare.to_str().unwrap(),
            ],
        )
        .await
        .unwrap();
        git(&seed, &["init", "--initial-branch=main"])
            .await
            .unwrap();
        git(&seed, &["config", "user.name", "Fixture"])
            .await
            .unwrap();
        git(&seed, &["config", "user.email", "fixture@example.test"])
            .await
            .unwrap();
        fs::write(seed.join("file.txt"), "one").unwrap();
        git(&seed, &["add", "file.txt"]).await.unwrap();
        git(&seed, &["commit", "-m", "fixture"]).await.unwrap();
        let url = format!("file://{}", bare.display());
        git(&seed, &["remote", "add", "origin", &url])
            .await
            .unwrap();
        git(&seed, &["push", "origin", "main"]).await.unwrap();
        let old = git(&bare, &["rev-parse", "refs/heads/main"]).await.unwrap();
        let absent = unavailable_executor(PushExecutorMode::Auto).await;
        for provider in [Provider::GitHub, Provider::GitLab] {
            let reserved = BTreeSet::from(["release".into()]);
            let local = LocalGit::new(&temp.0.join(provider.id()), provider, &reserved)
                .unwrap()
                .with_server_push(Some(&absent));
            let input = Checkout {
                account_id: "fixture".into(),
                repository: "team/repo".into(),
                destination: "projects/repo".into(),
                mode: "git".into(),
                reference: "main".into(),
                overwrite: false,
            };
            let access = || CheckoutAccess {
                url: &url,
                auth_scope: "",
                header: "",
                fallback_without_auth: false,
            };
            let result = local.checkout(&input, access()).await.unwrap();
            assert_eq!(result["path"], "projects/repo");
            assert_eq!(result["git_metadata"], true);
            assert!(local.checkout(&input, access()).await.is_err());
            let target = local.destination(&input.destination).unwrap();
            let credential = "https://oauth2:fixture-secret@example.test/team/repo.git";
            let authority = || Authority {
                repository: "team/repo",
                account_id: "fixture",
                url: &url,
                accepted: vec![url.clone()],
                name: "Fixture",
                email: "fixture@example.test",
                credential,
            };
            let hook = target.join(".git/hooks/pre-push");
            let project_hook = format!(
                r#"#!/bin/sh
{}
# This is a project-owned composite, NOT a standalone Briareus guard.
set -eu
common=$(git rev-parse --path-format=absolute --git-common-dir)
printf '%s\n' "$@" > "$common/project-argv"
cat > "$common/project-stdin"
test ! -f "$common/deny-project"
"#,
                local.marker()
            );
            fs::write(&hook, &project_hook).unwrap();
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
            let outside = temp.0.join("protected-outside");
            fs::write(&outside, "unchanged").unwrap();
            let credential_path = target.join(".git").join(local.credential_file());
            symlink(&outside, &credential_path).unwrap();
            // Stale explicit author/committer keys override user.* in Git.
            // Authorization must replace them rather than let Git guess.
            for (key, value) in [
                ("user.name", "Old identity"),
                ("user.email", "old@example.test"),
                ("author.name", "Stale author"),
                ("author.email", "stale-author@example.test"),
                ("committer.name", "Stale committer"),
                ("committer.email", "stale-committer@example.test"),
            ] {
                git(&target, &["config", "--local", "--add", key, value])
                    .await
                    .unwrap();
            }
            git(
                &target,
                &[
                    "config",
                    "--local",
                    "--add",
                    "author.name",
                    "Duplicate author",
                ],
            )
            .await
            .unwrap();
            let auth = local
                .authorize(&input.destination, "origin", authority())
                .await
                .unwrap();
            assert_eq!(auth["authorized"], true);
            assert_eq!(
                auth["git_identity"],
                json!({"name":"Fixture","email":"fixture@example.test","author_verified":true,"committer_verified":true,"scope":"common_git_directory"})
            );
            assert_eq!(
                git(&target, &["config", "--local", "--get-all", "author.name"])
                    .await
                    .unwrap(),
                "Fixture"
            );
            assert_eq!(
                git(
                    &target,
                    &["config", "--local", "--get", "user.useConfigOnly"]
                )
                .await
                .unwrap(),
                "true"
            );
            assert!(!auth.to_string().contains("fixture-secret"));
            assert_eq!(fs::read_to_string(&outside).unwrap(), "unchanged");
            assert_eq!(
                fs::metadata(&credential_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&hook).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert!(!credential_path.is_symlink());
            assert!(
                fs::read_to_string(&credential_path)
                    .unwrap()
                    .contains("fixture-secret")
            );
            let backup = target.join(".git/hooks/pre-push.briareus-project");
            assert_eq!(fs::read_to_string(&backup).unwrap(), project_hook);
            assert_eq!(
                fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
                0o755
            );
            // Repeated credential refresh is idempotent and preserves the exact project hook.
            let wrapper = fs::read(&hook).unwrap();
            local
                .authorize(&input.destination, "origin", authority())
                .await
                .unwrap();
            assert_eq!(fs::read(&hook).unwrap(), wrapper);
            assert_eq!(fs::read_to_string(&backup).unwrap(), project_hook);
            fs::write(target.join("file.txt"), provider.id()).unwrap();
            git(&target, &["add", "file.txt"]).await.unwrap();
            git(&target, &["commit", "-m", "fixture change"])
                .await
                .unwrap();
            assert_eq!(
                git(&target, &["show", "-s", "--format=%an|%ae|%cn|%ce", "HEAD"])
                    .await
                    .unwrap(),
                "Fixture|fixture@example.test|Fixture|fixture@example.test"
            );
            let push = |branch: &str, expected: &str| Push {
                account_id: "fixture".into(),
                repository: "team/repo".into(),
                destination: input.destination.clone(),
                branch: branch.into(),
                remote: "origin".into(),
                set_upstream: true,
                expected_remote_sha: expected.into(),
            };
            assert!(
                local
                    .push(&push("main", ""), "fixture", "another/repo", &url, false)
                    .await
                    .is_err()
            );
            assert!(
                local
                    .push(&push("Release", ""), "fixture", "team/repo", &url, false)
                    .await
                    .is_err()
            );
            let branch = format!("test-{}", provider.id());
            let result = local
                .push(&push(&branch, ""), "fixture", "team/repo", &url, false)
                .await
                .unwrap();
            let PushResult::Done(result) = result else {
                panic!("unexpected refresh")
            };
            assert_eq!(result["pushed"], true);
            assert_eq!(result["execution_backend"], "native");
            assert!(!result.to_string().contains("fixture-secret"));
            assert_eq!(
                result["head"],
                git(&bare, &["rev-parse", &format!("refs/heads/{branch}")])
                    .await
                    .unwrap()
            );
            assert_eq!(
                old,
                git(&bare, &["rev-parse", "refs/heads/main"]).await.unwrap()
            );
            if provider == Provider::GitLab {
                let current = result["head"].as_str().unwrap();
                fs::write(target.join("file.txt"), "next").unwrap();
                git(&target, &["add", "file.txt"]).await.unwrap();
                git(&target, &["commit", "-m", "lease fixture"])
                    .await
                    .unwrap();
                // Real lease check must reject a stale expectation before moving the ref.
                assert!(
                    local
                        .push(
                            &push(&branch, &"0".repeat(40)),
                            "fixture",
                            "team/repo",
                            &url,
                            false
                        )
                        .await
                        .is_err()
                );
                assert_eq!(
                    current,
                    git(&bare, &["rev-parse", &format!("refs/heads/{branch}")])
                        .await
                        .unwrap()
                );
                let PushResult::Done(leased) = local
                    .push(&push(&branch, current), "fixture", "team/repo", &url, false)
                    .await
                    .unwrap()
                else {
                    panic!("unexpected refresh")
                };
                assert_eq!(leased["force_with_lease"], true);
                assert_eq!(leased["expected_remote_sha"], current);
                assert_ne!(leased["head"], current);
            }
            // Once the Server POST is attempted, even a failed HTTP response
            // must not replay publication natively. The remote branch must
            // remain absent in this fixture for each provider.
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
            let online =
                ServerPush::new("fixture-token".into(), endpoint, PushExecutorMode::Auto).unwrap();
            let delegated = LocalGit::new(&local.root, provider, &reserved)
                .unwrap()
                .with_server_push(Some(&online));
            let uncertain = format!("uncertain-{}", provider.id());
            assert!(
                delegated
                    .push(&push(&uncertain, ""), "fixture", "team/repo", &url, false)
                    .await
                    .is_err()
            );
            assert!(
                git(
                    &bare,
                    &["show-ref", "--verify", &format!("refs/heads/{uncertain}")]
                )
                .await
                .is_err()
            );
            task.abort();
            let common = target.join(".git");
            let stdin = fs::read_to_string(common.join("project-stdin")).unwrap();
            assert!(stdin.contains(&format!("refs/heads/{branch}")));
            assert_eq!(
                fs::read_to_string(common.join("project-argv")).unwrap(),
                format!("origin\n{url}\n")
            );
            // Both the ordinary Git and MCP paths enforce guards and project checks.
            assert!(
                command(
                    &target,
                    &["push", "origin", "HEAD:refs/heads/release"],
                    None,
                    30
                )
                .await
                .is_err()
            );
            let empty = BTreeSet::new();
            let unreserved = LocalGit::new(&local.root, provider, &empty)
                .unwrap()
                .with_server_push(Some(&absent));
            unreserved
                .authorize(&input.destination, "origin", authority())
                .await
                .unwrap();
            assert_eq!(fs::read_to_string(&backup).unwrap(), project_hook);
            fs::write(common.join("deny-project"), "").unwrap();
            let denied = format!("denied-{}", provider.id());
            assert!(
                unreserved
                    .push(&push(&denied, ""), "fixture", "team/repo", &url, false)
                    .await
                    .is_err()
            );
            assert!(
                git(
                    &bare,
                    &["show-ref", "--verify", &format!("refs/heads/{denied}")]
                )
                .await
                .is_err()
            );
            fs::remove_file(common.join("deny-project")).unwrap();
            // The common Git directory is reused from a linked worktree.
            let linked = format!("linked-{}", provider.id());
            let linked_path = target.join(".worktrees").join(&linked);
            git(
                &target,
                &[
                    "worktree",
                    "add",
                    "-b",
                    &linked,
                    linked_path.to_str().unwrap(),
                ],
            )
            .await
            .unwrap();
            let mut linked_push = push(&linked, "");
            linked_push.destination = format!("{}/.worktrees/{linked}", input.destination);
            unreserved
                .authorize(&linked_push.destination, "origin", authority())
                .await
                .unwrap();
            let prior_credential = assert_linked_reauthorization(
                &unreserved,
                &linked_push.destination,
                &target,
                &linked_path,
                &credential_path,
                authority(),
            )
            .await;
            git(
                &target,
                &["config", "--local", "extensions.worktreeConfig", "true"],
            )
            .await
            .unwrap();
            git(
                &linked_path,
                &["config", "--worktree", "author.name", "Worktree Override"],
            )
            .await
            .unwrap();
            assert!(
                unreserved
                    .authorize(&linked_push.destination, "origin", authority())
                    .await
                    .is_err()
            );
            assert_eq!(fs::read(&credential_path).unwrap(), prior_credential);
            git(
                &linked_path,
                &["config", "--worktree", "--unset", "author.name"],
            )
            .await
            .unwrap();
            unreserved
                .authorize(&linked_push.destination, "origin", authority())
                .await
                .unwrap();
            assert!(matches!(
                unreserved
                    .push(&linked_push, "fixture", "team/repo", &url, false)
                    .await
                    .unwrap(),
                PushResult::Done(_)
            ));
            assert_eq!(fs::read_to_string(&backup).unwrap(), project_hook);
            git(&target, &["config", "core.hooksPath", "custom-hooks"])
                .await
                .unwrap();
            assert!(
                unreserved
                    .authorize(&input.destination, "origin", authority())
                    .await
                    .is_err()
            );
            assert_eq!(fs::read(&hook).unwrap(), wrapper);
            let custom = target.join("custom-hooks");
            fs::create_dir(&custom).unwrap();
            let custom_hook = custom.join("pre-push");
            fs::write(&custom_hook, &project_hook).unwrap();
            fs::set_permissions(&custom_hook, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                local
                    .authorize(&input.destination, "origin", authority())
                    .await
                    .is_err()
            );
            unreserved
                .authorize(&input.destination, "origin", authority())
                .await
                .unwrap();
            let custom_branch = format!("custom-{}", provider.id());
            assert!(matches!(
                unreserved
                    .push(
                        &push(&custom_branch, ""),
                        "fixture",
                        "team/repo",
                        &url,
                        false
                    )
                    .await
                    .unwrap(),
                PushResult::Done(_)
            ));
            assert_eq!(fs::read_to_string(&custom_hook).unwrap(), project_hook);
            git(&target, &["config", "--unset", "core.hooksPath"])
                .await
                .unwrap();
            // Fetch and push URL checks must both match; do not use arbitrary remotes.
            git(
                &target,
                &[
                    "remote",
                    "set-url",
                    "--push",
                    "origin",
                    "https://example.test/unrelated.git",
                ],
            )
            .await
            .unwrap();
            assert!(
                local
                    .push(&push(&branch, ""), "fixture", "team/repo", &url, false)
                    .await
                    .is_err()
            );
            assert!(
                local
                    .authorize(&input.destination, "origin", authority())
                    .await
                    .is_err()
            );
            assert!(local.destination("../outside").is_err());
            assert!(local.destination("/tmp/absolute").is_err());
            let mut snapshot = input;
            snapshot.mode = "snapshot".into();
            snapshot.destination = "snapshots/repo".into();
            let result = local.checkout(&snapshot, access()).await.unwrap();
            assert_eq!(result["git_metadata"], false);
            assert!(
                !local
                    .destination(&snapshot.destination)
                    .unwrap()
                    .join(".git")
                    .exists()
            );
        }
    }
}
