//! Transparent terminal toolchain decorators. Package resolution and compilation
//! remain native; only managed defaults and advisory lifecycle leases are added.
use anyhow::{Context, Result, ensure};
use briareus_server::cache_ownership;
use serde::Deserialize;
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const TOOLS: &[&str] = &[
    "cargo",
    "rustc",
    "bun",
    "bunx",
    "uv",
    "uvx",
    "npm",
    "npx",
    "pnpm",
    "gradle",
    "mvn",
    "pip",
    "pip3",
    "go",
    "cmake",
    "ninja",
    "ccache",
    "sccache",
    "platformio",
    "pio",
];

fn original(tool: &OsStr) -> Result<PathBuf> {
    let own = fs::metadata(env::current_exe()?)?;
    let cwd = env::current_dir()?;
    for directory in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        // Preserve the basename of a rustup proxy or other native symlink.
        let path = cwd.join(directory).join(tool);
        if let Ok(meta) = path.metadata()
            && meta.is_file()
            && meta.permissions().mode() & 0o111 != 0
            && (meta.dev(), meta.ino()) != (own.dev(), own.ino())
        {
            return Ok(path);
        }
    }
    anyhow::bail!("original tool is not installed")
}

struct Native {
    path: PathBuf,
    rust_root: Option<PathBuf>,
}

impl Native {
    fn resolve(name: &str) -> Result<Self> {
        let path = original(OsStr::new(name))?;
        let rust_root = env::var_os("BRIAREUS_SERVER_WORKSPACE")
            .map(PathBuf::from)
            .map(|p| p.join("toolchains"));
        // The existing shared Rust launchers bootstrap the node's rustup
        // proxies. Select that same proxy in Server, without their PATH
        // prepend (which would hide decorators from nested build scripts).
        if let Some(root) = rust_root
            && matches!(name, "cargo" | "rustc")
            && path == root.join("bin").join(name)
            && root.join("rust/cargo/bin").join(name).is_file()
        {
            return Ok(Self {
                path: root.join("rust/cargo/bin").join(name),
                rust_root: Some(root),
            });
        }
        Ok(Self {
            path,
            rust_root: None,
        })
    }

    fn cargo_home(&self) -> Option<PathBuf> {
        env::var_os("CARGO_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                self.rust_root
                    .as_ref()
                    .and_then(|root| root.parent())
                    .map(|root| root.join("caches/cargo"))
            })
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        if let Some(root) = &self.rust_root {
            command
                .env("RUSTUP_HOME", root.join("rust/rustup"))
                .env("RUSTUP_AUTO_INSTALL", "0");
            if let Some(home) = self.cargo_home() {
                command.env("CARGO_HOME", home);
            }
        }
        command
    }
}

struct Managed {
    projects: PathBuf,
    cache: PathBuf,
    cwd: PathBuf,
}

impl Managed {
    fn current() -> Option<Self> {
        let workspace = PathBuf::from(env::var_os("BRIAREUS_SERVER_WORKSPACE")?)
            .canonicalize()
            .ok()?;
        let projects = workspace.join("projects").canonicalize().ok()?;
        let cwd = env::current_dir().ok()?.canonicalize().ok()?;
        let cache = PathBuf::from(env::var_os("BRIAREUS_SERVER_CACHE_ROOT")?);
        if !cache.is_absolute() || !cache.is_dir() {
            return None;
        }
        // Package leases follow the effective shared store even when a
        // command runs outside projects. Cargo build routing is scoped below.
        Some(Self {
            projects,
            cache: cache.canonicalize().ok()?,
            cwd,
        })
    }
}

struct Args<'a> {
    words: Vec<&'a OsStr>,
}

impl<'a> Args<'a> {
    fn new(args: &'a [OsString]) -> Self {
        Self {
            words: args
                .iter()
                .map(OsString::as_os_str)
                .take_while(|v| *v != "--")
                .collect(),
        }
    }

    fn has(&self, flag: &str) -> bool {
        self.words.iter().any(|word| {
            *word == flag
                || word.to_str().is_some_and(|s| {
                    s.strip_prefix(flag)
                        .is_some_and(|rest| rest.starts_with('='))
                })
        })
    }

    fn has_prefix(&self, prefix: &str) -> bool {
        self.words
            .iter()
            .any(|word| word.to_str().is_some_and(|s| s.starts_with(prefix)))
    }

    fn value(&self, flag: &str) -> Option<OsString> {
        let mut words = self.words.iter();
        while let Some(word) = words.next() {
            if *word == flag {
                return words.next().map(|value| value.to_os_string());
            }
            if let Some(s) = word.to_str()
                && let Some(value) = s.strip_prefix(flag).and_then(|rest| rest.strip_prefix('='))
            {
                return Some(value.into());
            }
        }
        None
    }

    fn verb(&self) -> Option<&str> {
        let mut words = self.words.iter();
        while let Some(word) = words.next() {
            let word = word.to_str()?;
            if matches!(
                word,
                "--cwd"
                    | "--directory"
                    | "--project"
                    | "--cache-dir"
                    | "--cache"
                    | "--registry"
                    | "--config-file"
                    | "--config"
                    | "--python"
                    | "--index-url"
                    | "--color"
                    | "--loglevel"
                    | "--prefix"
                    | "--globalconfig"
                    | "--userconfig"
                    | "-C"
            ) {
                words.next()?;
            } else if !word.starts_with(['-', '+']) {
                return Some(word);
            }
        }
        None
    }

    fn quiet_or_help(&self) -> bool {
        ["--help", "-h", "--version", "-V"]
            .iter()
            .any(|flag| self.has(flag))
            || self
                .verb()
                .is_some_and(|verb| matches!(verb, "help" | "version"))
    }
}

#[derive(Clone, Copy)]
struct LeaseSpec {
    key: &'static str,
    exclusive: bool,
}

struct PackagePolicy {
    key: &'static str,
    vars: &'static [(&'static str, &'static str)],
    verbs: &'static [&'static str],
}

fn package_policy(tool: &str) -> Option<PackagePolicy> {
    let (key, vars, verbs): (&str, &[(&str, &str)], &[&str]) = match tool {
        "bun" => (
            "bun",
            &[("BUN_INSTALL_CACHE_DIR", "bun")],
            &[
                "install", "i", "add", "remove", "update", "link", "unlink", "pm", "x",
            ],
        ),
        "bunx" => ("bun", &[("BUN_INSTALL_CACHE_DIR", "bun")], &[]),
        "uvx" => ("uv", &[("UV_CACHE_DIR", "uv")], &[]),
        "npx" => ("npm", &[("npm_config_cache", "npm")], &[]),
        "uv" => (
            "uv",
            &[("UV_CACHE_DIR", "uv")],
            &[
                "sync", "run", "pip", "tool", "cache", "lock", "add", "remove", "build", "python",
            ],
        ),
        "npm" => (
            "npm",
            &[("npm_config_cache", "npm")],
            &[
                "install",
                "i",
                "ci",
                "update",
                "exec",
                "cache",
                "rebuild",
                "pack",
                "uninstall",
            ],
        ),
        "pip" | "pip3" => (
            "pip",
            &[("PIP_CACHE_DIR", "pip")],
            &["install", "download", "wheel", "cache"],
        ),
        "go" => (
            "go",
            &[("GOCACHE", "go-build"), ("GOMODCACHE", "go-mod")],
            &[
                "build", "test", "run", "install", "mod", "get", "clean", "list", "vet", "generate",
            ],
        ),
        "ccache" => ("ccache", &[("CCACHE_DIR", "ccache")], &[]),
        "sccache" => ("sccache", &[("SCCACHE_DIR", "sccache")], &[]),
        "platformio" | "pio" => (
            "platformio",
            &[("PLATFORMIO_CACHE_DIR", "platformio")],
            &["run", "pkg", "platform", "lib", "system", "test"],
        ),
        _ => return None,
    };
    Some(PackagePolicy { key, vars, verbs })
}

fn is_cache_cleanup(tool: &str, args: &Args<'_>) -> bool {
    match tool {
        "bun" => args.verb() == Some("pm") && args.has("cache") && args.has("rm"),
        "uv" => args.verb() == Some("cache") && (args.has("clean") || args.has("prune")),
        "npm" => args.verb() == Some("cache") && args.has("clean"),
        "pip" | "pip3" => args.verb() == Some("cache") && (args.has("purge") || args.has("remove")),
        "go" => {
            args.verb() == Some("clean")
                && (args.has("-cache")
                    || args.has("-modcache")
                    || args.has("-testcache")
                    || args.has("-fuzzcache"))
        }
        // A compiler invocation is ccache <compiler> <compiler args>.
        // In that form -c belongs to the compiler, not cache cleanup.
        "ccache" => {
            args.words
                .first()
                .is_some_and(|word| word.to_str().is_some_and(|word| word.starts_with('-')))
                && (args.has("--clear")
                    || args.has("-C")
                    || args.has("--cleanup")
                    || args.has("-c"))
        }
        "platformio" | "pio" => args.verb() == Some("system") && args.has("prune"),
        _ => false,
    }
}

fn same_cache(path: &Path, expected: &Path, cwd: &Path) -> bool {
    let path = cwd.join(path);
    path == expected
        || path
            .metadata()
            .ok()
            .zip(expected.metadata().ok())
            .is_some_and(|(a, b)| (a.dev(), a.ino()) == (b.dev(), b.ino()))
}

fn package_cache_path(tool: &str, var: &str, args: &Args<'_>) -> Option<PathBuf> {
    let explicit = match tool {
        "bun" | "bunx" | "uv" | "uvx" | "pip" | "pip3" => args.value("--cache-dir"),
        "npm" | "npx" => args
            .value("--cache")
            .or_else(|| env::var_os("NPM_CONFIG_CACHE")),
        _ => None,
    };
    explicit.or_else(|| env::var_os(var)).map(PathBuf::from)
}

fn package_lease(tool: &str, args: &Args<'_>, context: &Managed) -> Option<LeaseSpec> {
    let policy = package_policy(tool)?;
    if !policy.verbs.is_empty() && !args.verb().is_some_and(|verb| policy.verbs.contains(&verb)) {
        return None;
    }
    if matches!(tool, "uv" | "uvx" | "pip" | "pip3")
        && (args.has("--no-cache") || args.has("--no-cache-dir"))
    {
        return None;
    }
    // Explicit overrides remain native. Still protect the same shared
    // store if a caller spells its path explicitly or through a mount alias.
    let managed = policy.vars.iter().any(|(var, name)| {
        package_cache_path(tool, var, args)
            .is_some_and(|p| same_cache(&p, &context.cache.join(name), &context.cwd))
    });
    managed.then_some(LeaseSpec {
        key: policy.key,
        exclusive: is_cache_cleanup(tool, args),
    })
}

#[derive(Deserialize)]
struct CargoPaths {
    workspace_root: PathBuf,
    target_directory: PathBuf,
    build_directory: PathBuf,
}

struct CargoPlan {
    build_dir: PathBuf,
    resolved_build_dir: PathBuf,
    owner: PathBuf,
    lease_key: String,
    exclusive: bool,
}

fn cargo_config_present(context: &Managed, native: &Native) -> bool {
    context
        .cwd
        .ancestors()
        .any(|dir| dir.join(".cargo/config").exists() || dir.join(".cargo/config.toml").exists())
        || native
            .cargo_home()
            .is_some_and(|home| home.join("config").exists() || home.join("config.toml").exists())
}

fn cargo_probe(native: &Native, args: &Args<'_>, build_dir: &Path) -> Option<CargoPaths> {
    let mut command = native.command();
    command.env("CARGO_BUILD_BUILD_DIR", build_dir);
    if let Some(selector) = args
        .words
        .first()
        .filter(|v| v.to_str().is_some_and(|s| s.starts_with('+')))
    {
        command.arg(selector);
    }
    command.args([
        "metadata",
        "--offline",
        "--format-version",
        "1",
        "--no-deps",
    ]);
    if let Some(manifest) = args.value("--manifest-path") {
        command.arg("--manifest-path").arg(manifest);
    }
    let output = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| serde_json::from_slice(&output.stdout).ok())
        .flatten()
}

// The acknowledgement belongs to this single Cargo invocation. Consume it
// before invoking native Cargo, which does not know this Server-only option.
// Arguments after the first "--" belong to the executed program, not Cargo.
fn take_cache_confirmation(name: &str, argv: Vec<OsString>) -> Result<(Vec<OsString>, bool)> {
    if name != "cargo" {
        return Ok((argv, false));
    }
    let mut result = Vec::with_capacity(argv.len());
    let mut confirmed = false;
    let mut program_args = false;
    for arg in argv {
        if arg == "--" {
            program_args = true;
        }
        if !program_args && arg == "--server-cache-confirm" {
            ensure!(!confirmed, "duplicate --server-cache-confirm");
            confirmed = true;
        } else {
            result.push(arg);
        }
    }
    Ok((result, confirmed))
}

fn cargo_compiles(args: &Args<'_>) -> bool {
    matches!(
        args.verb(),
        Some(
            "build"
                | "b"
                | "check"
                | "c"
                | "test"
                | "t"
                | "run"
                | "r"
                | "bench"
                | "doc"
                | "rustdoc"
                | "rustc"
                | "clippy"
        )
    )
}

// Check when Cargo starts, before invoking its native compiler.
// Project-local target paths remain the default. Explicit rerouting of
// managed build intermediates requires one-command acknowledgement.
fn forbidden_cargo_build_override(
    args: &Args<'_>,
    context: &Managed,
    native: &Native,
) -> Option<&'static str> {
    if !context.cwd.starts_with(&context.projects) || !cargo_compiles(args) {
        return None;
    }
    for key in ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"] {
        if env::var_os(key).is_some() {
            return Some(key);
        }
    }
    let managed = context.cache.join("builds/cargo/{workspace-path-hash}");
    if env::var_os("CARGO_BUILD_BUILD_DIR").is_some_and(|value| Path::new(&value) != managed) {
        return Some("CARGO_BUILD_BUILD_DIR");
    }
    if ["--target-dir", "--build-dir", "--config"]
        .iter()
        .any(|flag| args.has(flag))
        || args.has_prefix("-Z")
        || args.has_prefix("-C")
    {
        return Some("Cargo command-line build/config override");
    }
    cargo_config_present(context, native).then_some("Cargo configuration override")
}

fn cargo_plan(native: &Native, args: &Args<'_>, context: &Managed) -> Option<CargoPlan> {
    let verb = args.verb()?;
    if !context.cwd.starts_with(&context.projects) {
        return None;
    }
    if ![
        "build", "b", "check", "c", "test", "t", "run", "r", "bench", "doc", "rustdoc", "rustc",
        "clippy", "metadata", "clean",
    ]
    .contains(&verb)
    {
        return None;
    }
    let build_dir = context.cache.join("builds/cargo/{workspace-path-hash}");
    let inherited = env::var_os("CARGO_BUILD_BUILD_DIR")
        .map(PathBuf::from)
        .is_some_and(|p| p == build_dir);
    if ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"]
        .iter()
        .any(|var| env::var_os(var).is_some())
        || (env::var_os("CARGO_BUILD_BUILD_DIR").is_some() && !inherited)
        || ["--target-dir", "--build-dir", "--config"]
            .iter()
            .any(|flag| args.has(flag))
        || args.has_prefix("-Z")
        || args.has_prefix("-C")
        || cargo_config_present(context, native)
    {
        return None;
    }
    // Ask Cargo to resolve its own template. Never reimplement its hash
    // algorithm or derive ownership from a dependency file.
    let paths = cargo_probe(native, args, &build_dir)?;
    let root = paths.workspace_root.canonicalize().ok()?;
    if !root.starts_with(&context.projects)
        || paths.target_directory != root.join("target")
        || !cache_ownership::ordinary_build_path(&context.cache, &paths.build_directory)
    {
        return None;
    }
    Some(CargoPlan {
        build_dir,
        resolved_build_dir: paths.build_directory,
        lease_key: cache_ownership::lease_key(&root),
        owner: root,
        exclusive: verb == "clean",
    })
}

fn lease(root: &Path, key: &str, exclusive: bool) -> Result<File> {
    let directory = root.join(".leases");
    fs::create_dir_all(&directory)?;
    ensure!(
        !directory.symlink_metadata()?.file_type().is_symlink(),
        "invalid cache lease directory"
    );
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(directory.join(format!("{key}.lock")))?;
    let fd = file.as_raw_fd();
    let mode = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: fd belongs to the live File; the advisory lock follows the
    // same open file description through exec and is released on process exit.
    if unsafe { libc::flock(fd, mode | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            anyhow::bail!("managed cache has an active operation; retry after it finishes");
        }
        return Err(error.into());
    }
    // Keep the lock across native exec, including normal signal termination.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(file)
}

// JVM tools keep their native user-home configuration and only redirect
// reproducible leaves. A standalone decorator reports the effective
// managed layout; ./gradlew and ./mvnw use the same environment/links
// without requiring a replacement of project-owned wrapper scripts.
fn jvm_store(name: &str, args: &Args<'_>, context: &Managed) -> bool {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return false;
    };
    match name {
        "gradle" => {
            if args.has("--status")
                || args.has("--stop")
                || args.has("-g")
                || args.has("--gradle-user-home")
                || args.has_prefix("-g")
                || args.has_prefix("-Dgradle.user.home")
                || !args
                    .words
                    .iter()
                    .any(|v| !v.to_string_lossy().starts_with('-'))
            {
                return false;
            }
            env::var_os("GRADLE_USER_HOME").is_some_and(|p| {
                same_cache(
                    &PathBuf::from(p).join("caches"),
                    &context.cache.join("gradle/caches"),
                    &context.cwd,
                )
            })
        }
        "mvn" => {
            if ["-s", "--settings", "-gs", "--global-settings"]
                .iter()
                .any(|flag| args.has(flag))
                || args.has_prefix("-Dmaven.repo.local")
                || home.join(".m2/settings.xml").exists()
                || args.words.is_empty()
            {
                return false;
            }
            same_cache(
                &home.join(".m2/repository"),
                &context.cache.join("maven/repository"),
                &context.cwd,
            )
        }
        _ => false,
    }
}

// A nested Cargo invocation must not accidentally inherit a wrapper
// injected by its outer managed build. Explicit replacements still win.
fn clear_inherited_compiler_cache(command: &mut Command) {
    let wrapper = env::var_os("BRIAREUS_SERVER_SCCACHE_WRAPPER");
    if wrapper.is_some() && wrapper == env::var_os("RUSTC_WRAPPER") {
        command.env_remove("RUSTC_WRAPPER");
        command.env_remove("BRIAREUS_SERVER_SCCACHE_WRAPPER");
        if env::var_os("SCCACHE_BASEDIRS") == env::var_os("BRIAREUS_SERVER_SCCACHE_BASEDIRS") {
            command.env_remove("SCCACHE_BASEDIRS");
            command.env_remove("SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS");
            command.env_remove("BRIAREUS_SERVER_SCCACHE_BASEDIRS");
        }
    }
}

// Apply the verified local-only sccache mode to ordinary managed Cargo
// builds. Native compiler/project overrides always win.
fn configure_sccache(command: &mut Command, plan: &CargoPlan, context: &Managed, args: &Args<'_>) {
    if env::var("BRIAREUS_SERVER_SCCACHE_MANAGED").ok().as_deref() != Some("1")
        || env::var("TERMINAL_SCCACHE_ENABLED").ok().as_deref() != Some("true")
        || matches!(args.verb(), Some("metadata" | "clean"))
        || [
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            "SCCACHE_BASEDIRS",
            "SCCACHE_SERVER_PORT",
        ]
        .iter()
        .any(|key| env::var_os(key).is_some())
        || env::var_os("SCCACHE_CONF").as_deref() != Some(OsStr::new("/dev/null"))
        || env::vars_os().any(|(key, _)| {
            key.to_str().is_some_and(|key| {
                key.starts_with("SCCACHE_")
                    && ![
                        "SCCACHE_DIR",
                        "SCCACHE_CACHE_SIZE",
                        "SCCACHE_SERVER_UDS",
                        "SCCACHE_CONF",
                        "SCCACHE_CLIENT_SIDE",
                        "SCCACHE_ALLOW_INCREMENTAL",
                        "SCCACHE_IGNORE_SERVER_IO_ERROR",
                    ]
                    .contains(&key)
            })
        })
    {
        return;
    }
    let Some(directory) = env::var_os("SCCACHE_DIR").map(PathBuf::from) else {
        return;
    };
    let socket = context.cache.join(".sccache.sock");
    if !same_cache(&directory, &context.cache.join("sccache"), &context.cwd)
        || env::var_os("SCCACHE_SERVER_UDS")
            .map(PathBuf::from)
            .as_ref()
            != Some(&socket)
    {
        return;
    }
    // Use only the image-owned, SHA-pinned release, not an arbitrary PATH
    // installation of an older or differently configured compiler cache.
    let compiler_cache = Path::new("/usr/local/bin/sccache");
    if !compiler_cache
        .metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    {
        return;
    }
    let Ok(basedirs) =
        env::join_paths([plan.resolved_build_dir.clone(), plan.owner.join("target")])
    else {
        return;
    };
    command
        .env("RUSTC_WRAPPER", compiler_cache)
        .env("BRIAREUS_SERVER_SCCACHE_WRAPPER", compiler_cache)
        .env("SCCACHE_BASEDIRS", &basedirs)
        .env("BRIAREUS_SERVER_SCCACHE_BASEDIRS", basedirs)
        .env(
            "SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS",
            "CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH,OUT_DIR",
        );
}

fn require_cache_or_confirm(name: &str, args: &Args<'_>, confirmed: bool) -> Result<()> {
    if name != "cargo"
        || !cargo_compiles(args)
        || env::var_os("BRIAREUS_SERVER_CACHE_ROOT").is_none()
        || !env::var_os("BRIAREUS_SERVER_WORKSPACE")
            .map(PathBuf::from)
            .is_some_and(|workspace| {
                env::current_dir().is_ok_and(|cwd| cwd.starts_with(workspace.join("projects")))
            })
    {
        return Ok(());
    }
    if !confirmed {
        anyhow::bail!(
            "WARNING: managed Server SSD cache is unavailable; the build has NOT started. \
             Do not silently fall back to system NVMe. Check the SSD mount, clean only \
             verified disposable cache data, and retry. If an exception is necessary, \
             rerun this same Cargo command with --server-cache-confirm before the verb. \
             Confirmation acknowledges this one build; it is not proof of owner approval."
        );
    }
    eprintln!(
        "[Server Hand] WARNING: SSD cache unavailable; --server-cache-confirm \
         acknowledged for this invocation. Building with native Cargo paths."
    );
    Ok(())
}

fn warn_cargo_override(
    args: &Args<'_>,
    context: &Managed,
    native: &Native,
    confirmed: bool,
) -> Result<()> {
    let Some(override_source) = forbidden_cargo_build_override(args, context, native) else {
        return Ok(());
    };
    if !confirmed {
        anyhow::bail!(
            "WARNING: Cargo build override ({override_source}) disables managed SSD \
             build-cache routing; the build has NOT started. The project-local target \
             is normally preserved. If the SSD is full, inspect cache-status/cache-prune \
             and clean the designated SSD cache safely instead of moving builds to NVMe. \
             To accept this override for ONE build, rerun the same command with \
             --server-cache-confirm before the Cargo verb. This flag acknowledges the \
             risk; it does not authenticate approval by the human owner."
        );
    }
    eprintln!(
        "[Server Hand] WARNING: Cargo override ({override_source}) explicitly confirmed \
         for this invocation; native build paths remain in effect."
    );
    Ok(())
}

fn managed_cargo_notice(args: &Args<'_>, context: &Managed) {
    if args.has("-q") || args.has("--quiet") || args.verb() == Some("metadata") {
        return;
    }
    if args.verb() != Some("clean")
        && let Ok(policy) = cache_ownership::RetentionPolicy::from_env()
        && let Ok(available) = cache_ownership::available_bytes(&context.cache)
        && policy.below_budget(available)
    {
        eprintln!(
            "[Server Hand] cargo: managed build directory (native target preserved; free space {:.1} GiB below advisory {} GiB budget)",
            available as f64 / 1073741824.0,
            policy.soft_free_gib
        );
    } else {
        eprintln!("[Server Hand] cargo: managed build directory (native target preserved)");
    }
}

struct Invocation<'a> {
    argv: &'a [OsString],
    confirmed: bool,
}

fn route(
    name: &str,
    invocation: Invocation<'_>,
    native: &Native,
    command: &mut Command,
) -> Result<Option<File>> {
    let args = Args::new(invocation.argv);
    if args.quiet_or_help() {
        return Ok(None);
    }
    let Some(context) = Managed::current() else {
        require_cache_or_confirm(name, &args, invocation.confirmed)?;
        return Ok(None);
    };
    if name == "cargo" {
        clear_inherited_compiler_cache(command);
        warn_cargo_override(&args, &context, native, invocation.confirmed)?;
        if let Some(plan) = cargo_plan(native, &args, &context) {
            let guard = lease(&context.cache, &plan.lease_key, plan.exclusive)?;
            cache_ownership::record(
                &context.cache,
                &plan.owner,
                &plan.resolved_build_dir,
                !plan.exclusive && args.verb() != Some("metadata"),
            )?;
            command
                .env("CARGO_BUILD_BUILD_DIR", &plan.build_dir)
                .env("BRIAREUS_SERVER_CARGO_DEFAULT", &plan.build_dir);
            configure_sccache(command, &plan, &context, &args);
            managed_cargo_notice(&args, &context);
            return Ok(Some(guard));
        }
        // A nested invocation with explicit native paths/configuration
        // must not inherit the previous decorator's injected default.
        let inherited = env::var_os("BRIAREUS_SERVER_CARGO_DEFAULT");
        if inherited.is_some() && inherited == env::var_os("CARGO_BUILD_BUILD_DIR") {
            command.env_remove("CARGO_BUILD_BUILD_DIR");
            command.env_remove("BRIAREUS_SERVER_CARGO_DEFAULT");
        }
    } else if let Some(spec) = package_lease(name, &args, &context) {
        let guard = lease(&context.cache, spec.key, spec.exclusive)?;
        // Compiler launchers may run thousands of times inside one native
        // build. Keep compiler output clean while still retaining the lease.
        if !args.has("-q")
            && !args.has("--quiet")
            && (!matches!(name, "ccache" | "sccache") || spec.exclusive)
        {
            eprintln!("[Server Hand] {name}: managed package/cache store");
        }
        return Ok(Some(guard));
    } else if matches!(name, "gradle" | "mvn")
        && jvm_store(name, &args, &context)
        && !args.has("-q")
        && !args.has("--quiet")
    {
        // Native Gradle/Maven locks are authoritative (including wrapper
        // processes and daemons). Do not advertise a false exclusive lease.
        eprintln!("[Server Hand] {name}: shared native JVM store");
    }
    Ok(None)
}

fn run() -> Result<()> {
    let mut args = env::args_os();
    let invocation = PathBuf::from(args.next().context("missing invocation")?);
    let name = invocation
        .file_name()
        .and_then(OsStr::to_str)
        .context("missing tool name")?;
    let argv: Vec<OsString> = args.collect();
    let (argv, confirmed) = take_cache_confirmation(name, argv)?;
    if name == "briareus-toolchain" && argv == [OsString::from("cache-status")] {
        let context = Managed::current().context("managed Server cache unavailable")?;
        println!(
            "{}",
            cache_ownership::inventory(&context.cache, &context.projects)?
        );
        return Ok(());
    }
    if name == "briareus-toolchain" && argv.first().is_some_and(|v| v == "cache-prune") {
        ensure!(
            argv.len() == 1 || (argv.len() == 2 && argv[1] == "--apply"),
            "usage: briareus-toolchain cache-prune [--apply]"
        );
        let context = Managed::current().context("managed Server cache unavailable")?;
        let policy = cache_ownership::RetentionPolicy::from_env()?;
        println!(
            "{}",
            serde_json::to_string(&cache_ownership::prune(
                &context.cache,
                &context.projects,
                policy,
                argv.len() == 2
            )?)?
        );
        return Ok(());
    }
    ensure!(TOOLS.contains(&name), "invoke using the original tool name");
    let native = Native::resolve(name)?;
    let mut command = native.command();
    let _guard = route(
        name,
        Invocation {
            argv: &argv,
            confirmed,
        },
        &native,
        &mut command,
    )?;
    // No shell interpolation, parent proxy, or stdout rewriting.
    let error = command.args(argv).exec();
    Err(error.into())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("[Server Hand] {error}");
        std::process::exit(1);
    }
}
