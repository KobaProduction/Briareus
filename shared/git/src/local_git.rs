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
    HandError::Invalid("local Git filesystem operation failed".into())
}
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}
fn redact(s: &str) -> String {
    let re = regex::Regex::new(r"(https?://)[^\s/@]+@").expect("fixed regex");
    re.replace_all(s, "$1[redacted]@").into_owned()
}
fn tail(s: &str) -> String {
    let mut chars = s.chars().rev().take(2048).collect::<Vec<_>>();
    chars.reverse();
    chars.into_iter().collect()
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

struct GitFailure {
    auth: bool,
    code: Option<i32>,
}
impl GitFailure {
    fn error(self) -> HandError {
        if self.auth {
            invalid("local Git authentication failed; authorize the selected checkout")
        } else {
            invalid(&format!(
                "local Git command failed or timed out (exit {:?})",
                self.code
            ))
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
    // Isolate Git from ambient repository paths, config injections and interactive credential prompts.
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(|s| s.starts_with("GIT_")) {
            cmd.env_remove(name);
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
        .map_err(|_| GitFailure {
            auth: false,
            code: None,
        })?
        .map_err(|_| GitFailure {
            auth: false,
            code: None,
        })?;
    if !r.status.success() {
        let detail = String::from_utf8_lossy(&r.stderr).to_lowercase();
        let auth = [
            "invalid username or token",
            "authentication failed",
            "could not read username",
            "could not read password",
            "http basic: access denied",
            "terminal prompts disabled",
        ]
        .iter()
        .any(|s| detail.contains(s));
        return Err(GitFailure {
            auth,
            code: r.status.code(),
        });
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
pub struct LocalGit<'a> {
    root: PathBuf,
    provider: Provider,
    reserved: &'a BTreeSet<String>,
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
        })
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
        if result.is_err() && auth.is_some() && access.fallback_without_auth {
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
    async fn hook(&self, target: &Path) -> Result<PathBuf, HandError> {
        let dir = target.join(".git");
        if !dir.is_dir() || dir.is_symlink() {
            return Err(invalid(
                "local Git authorization requires a regular .git directory",
            ));
        }
        let hook = dir.join("hooks/pre-push");
        let parent = hook.parent().ok_or(HandError::Configuration)?;
        if parent.is_symlink() || hook.is_symlink() {
            return Err(invalid("refusing symlinked Git hook path"));
        }
        if hook.exists()
            && !fs::read_to_string(&hook)
                .map_err(io_error)?
                .contains(self.marker())
        {
            return Err(invalid("existing pre-push hook is not managed by Koba"));
        }
        let hooks = optional(target, &["config", "--get", "core.hooksPath"]).await?;
        if !self.reserved.is_empty()
            && !hooks.is_empty()
            && target.join(hooks).canonicalize().ok() != parent.canonicalize().ok()
        {
            return Err(invalid(
                "custom core.hooksPath would bypass reserved-branch guard",
            ));
        }
        Ok(hook)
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
        format!(
            "#!/bin/sh\n{}\nset -eu\nreserved={}\nwhile read local_ref local_oid remote_ref remote_oid; do\n case \"$remote_ref\" in\n refs/heads/*) branch=${{remote_ref#refs/heads/}} ;;\n *) continue ;;\n esac\n lower=$(printf \"%s\" \"$branch\" | LC_ALL=C tr '[:upper:]' '[:lower:]')\n case \"$reserved\" in\n *\" $lower \"*) echo \"push to reserved branch denied: $branch\" >&2; exit 1 ;;\n esac\ndone\n",
            self.marker(),
            shell_quote(&reserved)
        )
    }
    async fn config(target: &Path, key: &str, value: &str) -> Result<(), HandError> {
        git(target, &["config", "--local", key, value]).await?;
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
        let hook = self.hook(&target).await?;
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
        if a.name.is_empty() || a.email.is_empty() || a.credential.is_empty() {
            return Err(HandError::InvalidResponse);
        }
        let prefix = self.prefix();
        let credential = target.join(".git").join(self.credential_file());
        fs::create_dir_all(hook.parent().ok_or(HandError::Configuration)?).map_err(io_error)?;
        Self::config(&target, &format!("{prefix}transportAuthorized"), "false").await?;
        atomic_write(&credential, &format!("{}\n", a.credential), 0o600)?;
        atomic_write(&hook, &self.guard(), 0o700)?;
        let helper = format!(
            "store --file={}",
            shell_quote(credential.to_str().ok_or(HandError::Configuration)?)
        );
        for (k, v) in [
            ("user.name".into(), a.name),
            ("user.email".into(), a.email),
            (format!("remote.{remote}.url"), a.url),
            ("credential.helper".into(), helper.as_str()),
            ("credential.useHttpPath".into(), "true"),
            (format!("{prefix}{}", self.resource_key()), a.repository),
            (format!("{prefix}accountId"), a.account_id),
        ] {
            Self::config(&target, &k, v).await?;
        }
        self.check_remote(&target, remote, &[a.url.to_owned()])
            .await?;
        Self::config(&target, &format!("{prefix}transportAuthorized"), "true").await?;
        let branch = git(&target, &["branch", "--show-current"]).await?;
        let mut result = json!({"authorized":true,"workspace":self.relative(&target)?,"remote":remote,"remote_url":a.url,"branch":branch,"account_id":a.account_id,"credential_storage":"git_credential_store","credential_file":format!(".git/{}",self.credential_file()),"push_mode":"ordinary_git"});
        result[self.resource_key()] = json!(a.repository);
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
            ("accountId", account_id),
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
        let guard = target.join(".git/hooks/pre-push");
        if self.reserved.is_empty()
            && guard.is_file()
            && !guard.is_symlink()
            && !target.join(".git").is_symlink()
            && !target.join(".git/hooks").is_symlink()
            && fs::read_to_string(&guard).is_ok_and(|s| s.contains(self.marker()))
        {
            fs::remove_file(guard).map_err(io_error)?;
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
        let output = match command(&target, &args, None, 120).await {
            Ok(s) => s,
            Err(e) if e.auth && !refreshed => return Ok(PushResult::RefreshRequired),
            Err(e) => return Err(e.error()),
        };
        let head = git(&target, &["rev-parse", "HEAD"]).await?;
        let mut result = json!({"pushed":true,"credential_refreshed":refreshed,"workspace":self.relative(&target)?,"remote":remote,"branch":branch,"head":head,"account_id":account_id,"git_output":tail(&redact(&output))});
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
        for provider in [Provider::GitHub, Provider::GitLab] {
            let reserved = BTreeSet::from(["release".into()]);
            let local = LocalGit::new(&temp.0.join(provider.id()), provider, &reserved).unwrap();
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
            fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
            assert!(
                local
                    .authorize(&input.destination, "origin", authority())
                    .await
                    .is_err()
            );
            fs::remove_file(&hook).unwrap();
            let outside = temp.0.join("protected-outside");
            fs::write(&outside, "unchanged").unwrap();
            let credential_path = target.join(".git").join(local.credential_file());
            symlink(&outside, &credential_path).unwrap();
            let auth = local
                .authorize(&input.destination, "origin", authority())
                .await
                .unwrap();
            assert_eq!(auth["authorized"], true);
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
            fs::write(target.join("file.txt"), provider.id()).unwrap();
            git(&target, &["add", "file.txt"]).await.unwrap();
            git(&target, &["commit", "-m", "fixture change"])
                .await
                .unwrap();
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
                    .push(&push("main", ""), "wrong-account", "team/repo", &url, false)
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
