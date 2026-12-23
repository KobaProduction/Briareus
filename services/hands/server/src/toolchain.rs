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

fn managed_rust_proxy(root: &Path, name: &str, path: &Path) -> Option<PathBuf> {
    let proxy = root.join("rust/cargo/bin").join(name);
    (matches!(name, "cargo" | "rustc") && path == root.join("bin").join(name) && proxy.is_file())
        .then_some(proxy)
}

impl Native {
    fn resolve(name: &str) -> Result<Self> {
        let path = original(OsStr::new(name))?;
        let rust_root = env::var_os("BRIAREUS_SERVER_WORKSPACE")
            .map(PathBuf::from)
            .map(|path| path.join("toolchains"));
        if let Some((root, proxy)) = rust_root.as_deref().and_then(|root| {
            managed_rust_proxy(root, name, &path).map(|proxy| (root.to_path_buf(), proxy))
        }) {
            return Ok(Self {
                path: proxy,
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

fn inferred_workspace(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .filter(|dir| dir.file_name() == Some(OsStr::new("projects")))
        .filter_map(Path::parent)
        .find(|root| root.join("caches/server/data").is_dir())
        .map(Path::to_path_buf)
}

impl Managed {
    fn current() -> Option<Self> {
        let cwd = env::current_dir().ok()?.canonicalize().ok()?;
        let workspace = env::var_os("BRIAREUS_SERVER_WORKSPACE")
            .map(PathBuf::from)
            .or_else(|| inferred_workspace(&cwd))?
            .canonicalize()
            .ok()?;
        let projects = workspace.join("projects").canonicalize().ok()?;
        let cache = env::var_os("BRIAREUS_SERVER_CACHE_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace.join("caches/server/data"));
        if !cache.is_absolute() || !cache.is_dir() {
            return None;
        }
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

const OPTIONS_WITH_VALUES: &[&str] = &[
    "--cwd",
    "--directory",
    "--project",
    "--cache-dir",
    "--cache",
    "--registry",
    "--config-file",
    "--config",
    "--python",
    "--index-url",
    "--color",
    "--loglevel",
    "--prefix",
    "--globalconfig",
    "--userconfig",
    "-C",
];

fn option_consumes_word(word: &str) -> bool {
    OPTIONS_WITH_VALUES.contains(&word)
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
            if option_consumes_word(word) {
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

const BUN_ACTIONS: &[&str] = &[
    "install", "i", "add", "remove", "update", "link", "unlink", "pm", "x",
];
const UV_ACTIONS: &[&str] = &[
    "sync", "run", "pip", "tool", "cache", "lock", "add", "remove", "build", "python",
];
const NPM_ACTIONS: &[&str] = &[
    "install",
    "i",
    "ci",
    "update",
    "exec",
    "cache",
    "rebuild",
    "pack",
    "uninstall",
];
const PIP_ACTIONS: &[&str] = &["install", "download", "wheel", "cache"];
const GO_ACTIONS: &[&str] = &[
    "build", "test", "run", "install", "mod", "get", "clean", "list", "vet", "generate",
];
const PLATFORMIO_ACTIONS: &[&str] = &["run", "pkg", "platform", "lib", "system", "test"];

#[derive(Clone, Copy)]
struct PackagePolicySpec {
    key: &'static str,
    vars: &'static [(&'static str, &'static str)],
    verbs: &'static [&'static str],
}

const PACKAGE_POLICIES: &[(&str, PackagePolicySpec)] = &[
    (
        "bun",
        PackagePolicySpec {
            key: "bun",
            vars: &[("BUN_INSTALL_CACHE_DIR", "bun")],
            verbs: BUN_ACTIONS,
        },
    ),
    (
        "bunx",
        PackagePolicySpec {
            key: "bun",
            vars: &[("BUN_INSTALL_CACHE_DIR", "bun")],
            verbs: &[],
        },
    ),
    (
        "uvx",
        PackagePolicySpec {
            key: "uv",
            vars: &[("UV_CACHE_DIR", "uv")],
            verbs: &[],
        },
    ),
    (
        "npx",
        PackagePolicySpec {
            key: "npm",
            vars: &[("npm_config_cache", "npm")],
            verbs: &[],
        },
    ),
    (
        "uv",
        PackagePolicySpec {
            key: "uv",
            vars: &[("UV_CACHE_DIR", "uv")],
            verbs: UV_ACTIONS,
        },
    ),
    (
        "npm",
        PackagePolicySpec {
            key: "npm",
            vars: &[("npm_config_cache", "npm")],
            verbs: NPM_ACTIONS,
        },
    ),
    (
        "pip",
        PackagePolicySpec {
            key: "pip",
            vars: &[("PIP_CACHE_DIR", "pip")],
            verbs: PIP_ACTIONS,
        },
    ),
    (
        "pip3",
        PackagePolicySpec {
            key: "pip",
            vars: &[("PIP_CACHE_DIR", "pip")],
            verbs: PIP_ACTIONS,
        },
    ),
    (
        "go",
        PackagePolicySpec {
            key: "go",
            vars: &[("GOCACHE", "go-build"), ("GOMODCACHE", "go-mod")],
            verbs: GO_ACTIONS,
        },
    ),
    (
        "ccache",
        PackagePolicySpec {
            key: "ccache",
            vars: &[("CCACHE_DIR", "ccache")],
            verbs: &[],
        },
    ),
    (
        "sccache",
        PackagePolicySpec {
            key: "sccache",
            vars: &[("SCCACHE_DIR", "sccache")],
            verbs: &[],
        },
    ),
    (
        "platformio",
        PackagePolicySpec {
            key: "platformio",
            vars: &[("PLATFORMIO_CACHE_DIR", "platformio")],
            verbs: PLATFORMIO_ACTIONS,
        },
    ),
    (
        "pio",
        PackagePolicySpec {
            key: "platformio",
            vars: &[("PLATFORMIO_CACHE_DIR", "platformio")],
            verbs: PLATFORMIO_ACTIONS,
        },
    ),
];

fn package_policy(tool: &str) -> Option<PackagePolicy> {
    PACKAGE_POLICIES
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, value)| PackagePolicy {
            key: value.key,
            vars: value.vars,
            verbs: value.verbs,
        })
}

fn go_cache_cleanup(args: &Args<'_>) -> bool {
    args.verb() == Some("clean")
        && ["-cache", "-modcache", "-testcache", "-fuzzcache"]
            .iter()
            .any(|flag| args.has(flag))
}

fn compiler_cache_cleanup(args: &Args<'_>) -> bool {
    args.words
        .first()
        .is_some_and(|word| word.to_str().is_some_and(|word| word.starts_with('-')))
        && ["--clear", "-C", "--cleanup", "-c"]
            .iter()
            .any(|flag| args.has(flag))
}

fn is_cache_cleanup(tool: &str, args: &Args<'_>) -> bool {
    match tool {
        "bun" => args.verb() == Some("pm") && args.has("cache") && args.has("rm"),
        "uv" => args.verb() == Some("cache") && (args.has("clean") || args.has("prune")),
        "npm" => args.verb() == Some("cache") && args.has("clean"),
        "pip" | "pip3" => args.verb() == Some("cache") && (args.has("purge") || args.has("remove")),
        "go" => go_cache_cleanup(args),
        // A compiler invocation is ccache <compiler> <args>, not maintenance.
        "ccache" => compiler_cache_cleanup(args),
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

fn uses_managed_package_cache(
    tool: &str,
    args: &Args<'_>,
    context: &Managed,
    policy: &PackagePolicy,
) -> bool {
    policy.vars.iter().any(|(var, name)| {
        package_cache_path(tool, var, args)
            .is_some_and(|path| same_cache(&path, &context.cache.join(name), &context.cwd))
    })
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
    uses_managed_package_cache(tool, args, context, &policy).then_some(LeaseSpec {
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

fn native_cargo_metadata_args(command: &mut Command, args: &Args<'_>) {
    if let Some(selector) = args
        .words
        .first()
        .filter(|word| word.to_str().is_some_and(|text| text.starts_with('+')))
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
}

fn native_cargo_metadata_command(native: &Native, args: &Args<'_>, build_dir: &Path) -> Command {
    let mut command = native.command();
    command.env("CARGO_BUILD_BUILD_DIR", build_dir);
    clear_inherited_target_directory(&mut command);
    native_cargo_metadata_args(&mut command, args);
    command
}

fn cargo_probe(native: &Native, args: &Args<'_>, build_dir: &Path) -> Option<CargoPaths> {
    let output = native_cargo_metadata_command(native, args, build_dir)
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

fn managed_cargo_verb(verb: &str) -> bool {
    [
        "build", "b", "check", "c", "test", "t", "run", "r", "bench", "doc", "rustdoc", "rustc",
        "clippy", "metadata", "clean",
    ]
    .contains(&verb)
}

fn native_cargo_override(
    native: &Native,
    args: &Args<'_>,
    context: &Managed,
    build_dir: &Path,
) -> bool {
    let inherited = env::var_os("CARGO_BUILD_BUILD_DIR")
        .map(PathBuf::from)
        .is_some_and(|path| path == build_dir);
    let managed_target = inherited_managed_target().is_some();
    (env::var_os("CARGO_TARGET_DIR").is_some() && !managed_target)
        || env::var_os("CARGO_BUILD_TARGET_DIR").is_some()
        || (env::var_os("CARGO_BUILD_BUILD_DIR").is_some() && !inherited)
        || ["--target-dir", "--build-dir", "--config"]
            .iter()
            .any(|flag| args.has(flag))
        || args.has_prefix("-Z")
        || args.has_prefix("-C")
        || cargo_config_present(context, native)
}

fn verified_cargo_owner(
    native: &Native,
    args: &Args<'_>,
    context: &Managed,
    build_dir: &Path,
) -> Option<(PathBuf, PathBuf)> {
    let paths = cargo_probe(native, args, build_dir)?;
    let root = paths.workspace_root.canonicalize().ok()?;
    if !root.starts_with(&context.projects)
        || paths.target_directory != root.join("target")
        || !cache_ownership::ordinary_build_path(&context.cache, &paths.build_directory)
    {
        return None;
    }
    Some((root, paths.build_directory))
}

fn cargo_plan(native: &Native, args: &Args<'_>, context: &Managed) -> Option<CargoPlan> {
    let verb = args.verb()?;
    if !context.cwd.starts_with(&context.projects) || !managed_cargo_verb(verb) {
        return None;
    }
    let build_dir = context.cache.join("builds/cargo/{workspace-path-hash}");
    if native_cargo_override(native, args, context, &build_dir) {
        return None;
    }
    let (owner, resolved_build_dir) = verified_cargo_owner(native, args, context, &build_dir)?;
    Some(CargoPlan {
        build_dir,
        resolved_build_dir,
        lease_key: cache_ownership::lease_key(&owner),
        owner,
        exclusive: verb == "clean",
    })
}

fn verified_lease_directory(root: &Path) -> Result<PathBuf> {
    let directory = root.join(".leases");
    fs::create_dir_all(&directory)?;
    ensure!(
        !directory.symlink_metadata()?.file_type().is_symlink(),
        "invalid cache lease directory"
    );
    Ok(directory)
}

fn open_cache_lease(directory: &Path, key: &str) -> Result<File> {
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(directory.join(format!("{key}.lock")))?)
}

fn hold_cache_lease(file: &File, exclusive: bool) -> Result<()> {
    let fd = file.as_raw_fd();
    let mode = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // The acquired advisory lock follows this open description through exec.
    if unsafe { libc::flock(fd, mode | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            anyhow::bail!("managed cache has an active operation; retry after it finishes");
        }
        return Err(error.into());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn lease(root: &Path, key: &str, exclusive: bool) -> Result<File> {
    let directory = verified_lease_directory(root)?;
    let file = open_cache_lease(&directory, key)?;
    hold_cache_lease(&file, exclusive)?;
    Ok(file)
}

// JVM tools keep their native user-home configuration and only redirect
// reproducible leaves. A standalone decorator reports the effective
// managed layout; ./gradlew and ./mvnw use the same environment/links
// without requiring a replacement of project-owned wrapper scripts.
fn explicit_gradle_configuration(args: &Args<'_>) -> bool {
    args.has("--status")
        || args.has("--stop")
        || args.has("-g")
        || args.has("--gradle-user-home")
        || args.has_prefix("-g")
        || args.has_prefix("-Dgradle.user.home")
        || !args
            .words
            .iter()
            .any(|word| !word.to_string_lossy().starts_with('-'))
}

fn gradle_store(args: &Args<'_>, context: &Managed) -> bool {
    if explicit_gradle_configuration(args) {
        return false;
    }
    env::var_os("GRADLE_USER_HOME").is_some_and(|path| {
        same_cache(
            &PathBuf::from(path).join("caches"),
            &context.cache.join("gradle/caches"),
            &context.cwd,
        )
    })
}

fn maven_store(args: &Args<'_>, context: &Managed, home: &Path) -> bool {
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

fn jvm_store(name: &str, args: &Args<'_>, context: &Managed) -> bool {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return false;
    };
    match name {
        "gradle" => gradle_store(args, context),
        "mvn" => maven_store(args, context, &home),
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
fn sccache_reserved_options() -> &'static [&'static str] {
    &[
        "SCCACHE_DIR",
        "SCCACHE_CACHE_SIZE",
        "SCCACHE_SERVER_UDS",
        "SCCACHE_CONF",
        "SCCACHE_CLIENT_SIDE",
        "SCCACHE_ALLOW_INCREMENTAL",
        "SCCACHE_IGNORE_SERVER_IO_ERROR",
    ]
}

fn custom_sccache_configuration() -> bool {
    env::vars_os().any(|(key, _)| {
        key.to_str().is_some_and(|key| {
            key.starts_with("SCCACHE_") && !sccache_reserved_options().contains(&key)
        })
    })
}

fn explicit_compiler_wrapper() -> bool {
    [
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        "SCCACHE_BASEDIRS",
        "SCCACHE_SERVER_PORT",
    ]
    .iter()
    .any(|key| env::var_os(key).is_some())
}

fn sccache_admitted(args: &Args<'_>) -> bool {
    env::var("BRIAREUS_SERVER_SCCACHE_MANAGED").ok().as_deref() == Some("1")
        && env::var("TERMINAL_SCCACHE_ENABLED").ok().as_deref() == Some("true")
        && !matches!(args.verb(), Some("metadata" | "clean"))
        && !explicit_compiler_wrapper()
        && env::var_os("SCCACHE_CONF").as_deref() == Some(OsStr::new("/dev/null"))
        && !custom_sccache_configuration()
}

fn expected_sccache_store(context: &Managed) -> bool {
    let Some(directory) = env::var_os("SCCACHE_DIR").map(PathBuf::from) else {
        return false;
    };
    let socket = context.cache.join(".sccache.sock");
    same_cache(&directory, &context.cache.join("sccache"), &context.cwd)
        && env::var_os("SCCACHE_SERVER_UDS")
            .map(PathBuf::from)
            .as_ref()
            == Some(&socket)
}

fn pinned_compiler_cache_available() -> bool {
    // Never use an unrelated PATH-resolved compiler cache for native builds.
    let compiler_cache = Path::new("/usr/local/bin/sccache");
    compiler_cache
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn set_native_compiler_cache(command: &mut Command, basedirs: OsString) {
    let compiler_cache = Path::new("/usr/local/bin/sccache");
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

fn configure_sccache(command: &mut Command, plan: &CargoPlan, context: &Managed, args: &Args<'_>) {
    if !sccache_admitted(args)
        || !expected_sccache_store(context)
        || !pinned_compiler_cache_available()
    {
        return;
    }
    let Ok(basedirs) =
        env::join_paths([plan.resolved_build_dir.clone(), plan.owner.join("target")])
    else {
        return;
    };
    set_native_compiler_cache(command, basedirs);
}

fn cargo_cache_hint(args: &Args<'_>, context: &Managed) {
    if args.has("-q") || args.has("--quiet") || args.verb() == Some("metadata") {
        return;
    }
    if args.verb() != Some("clean")
        && let Ok(policy) = cache_ownership::RetentionPolicy::from_env()
        && let Ok(available) = cache_ownership::available_bytes(&context.cache)
        && policy.below_budget(available)
    {
        eprintln!(
            "[Server Hand] cargo: managed SSD output (free space {:.1} GiB below advisory {} GiB budget)",
            available as f64 / 1073741824.0,
            policy.soft_free_gib,
        );
    } else {
        eprintln!("[Server Hand] cargo: managed SSD output");
    }
}

fn set_managed_cargo_paths(command: &mut Command, plan: &CargoPlan) {
    command
        .env("CARGO_BUILD_BUILD_DIR", &plan.build_dir)
        .env("BRIAREUS_SERVER_CARGO_DEFAULT", &plan.build_dir)
        .env("CARGO_TARGET_DIR", &plan.resolved_build_dir)
        .env(
            "BRIAREUS_SERVER_CARGO_TARGET_DEFAULT",
            &plan.resolved_build_dir,
        );
}

fn managed_cargo_route(
    plan: CargoPlan,
    args: &Args<'_>,
    context: &Managed,
    command: &mut Command,
) -> Result<Option<File>> {
    let guard = lease(&context.cache, &plan.lease_key, plan.exclusive)?;
    cache_ownership::record(
        &context.cache,
        &plan.owner,
        &plan.resolved_build_dir,
        !plan.exclusive && args.verb() != Some("metadata"),
    )?;
    set_managed_cargo_paths(command, &plan);
    configure_sccache(command, &plan, context, args);
    cargo_cache_hint(args, context);
    Ok(Some(guard))
}

fn inherited_managed_target() -> Option<OsString> {
    let marker = env::var_os("BRIAREUS_SERVER_CARGO_TARGET_DEFAULT")?;
    (env::var_os("CARGO_TARGET_DIR") == Some(marker.clone())).then_some(marker)
}

fn clear_inherited_target_directory(command: &mut Command) {
    if inherited_managed_target().is_some() {
        command.env_remove("CARGO_TARGET_DIR");
        command.env_remove("BRIAREUS_SERVER_CARGO_TARGET_DEFAULT");
    }
}

fn clear_inherited_build_directory(command: &mut Command) {
    let inherited = env::var_os("BRIAREUS_SERVER_CARGO_DEFAULT");
    if inherited.is_some() && inherited == env::var_os("CARGO_BUILD_BUILD_DIR") {
        command.env_remove("CARGO_BUILD_BUILD_DIR");
        command.env_remove("BRIAREUS_SERVER_CARGO_DEFAULT");
    }
    clear_inherited_target_directory(command);
}

fn require_ssd_destination(context: &Managed, path: &OsStr) -> Result<()> {
    let value = PathBuf::from(path);
    let absolute = if value.is_absolute() {
        value
    } else {
        context.cwd.join(value)
    };
    let parent = absolute
        .ancestors()
        .find(|p| p.exists())
        .context("Cargo build destination has no existing ancestor")?;
    ensure!(
        parent.metadata()?.dev() == context.cache.metadata()?.dev(),
        "Cargo build destination is not on the designated SSD"
    );
    Ok(())
}

fn require_native_cargo_configuration(
    native: &Native,
    args: &Args<'_>,
    context: &Managed,
) -> Result<()> {
    ensure!(
        !args.has("--config")
            && !args.has_prefix("-Z")
            && !args.has_prefix("-C")
            && !cargo_config_present(context, native),
        "Cargo custom configuration requires a reviewed SSD build path"
    );
    Ok(())
}

fn require_native_cargo_destinations(args: &Args<'_>, context: &Managed) -> Result<()> {
    let target = env::var_os("CARGO_TARGET_DIR")
        .or_else(|| args.value("--target-dir"))
        .context("Cargo requires an explicit SSD target when automatic routing is unavailable")?;
    require_ssd_destination(context, &target)?;
    for path in [
        env::var_os("CARGO_BUILD_BUILD_DIR"),
        env::var_os("CARGO_BUILD_TARGET_DIR"),
        args.value("--build-dir"),
    ]
    .into_iter()
    .flatten()
    {
        require_ssd_destination(context, &path)?;
    }
    Ok(())
}

fn reject_native_cargo_output(native: &Native, args: &Args<'_>, context: &Managed) -> Result<()> {
    let verb = args.verb().unwrap_or_default();
    if !context.cwd.starts_with(&context.projects)
        || !managed_cargo_verb(verb)
        || matches!(verb, "clean" | "metadata")
        || args.has("--help")
        || args.has("-h")
    {
        return Ok(());
    }
    if context.projects.metadata()?.dev() == context.cache.metadata()?.dev() {
        return Ok(());
    }
    require_native_cargo_configuration(native, args, context)?;
    require_native_cargo_destinations(args, context)
}

fn cargo_route(
    native: &Native,
    args: &Args<'_>,
    context: &Managed,
    command: &mut Command,
) -> Result<Option<File>> {
    clear_inherited_compiler_cache(command);
    if let Some(plan) = cargo_plan(native, args, context) {
        return managed_cargo_route(plan, args, context, command);
    }
    reject_native_cargo_output(native, args, context)?;
    clear_inherited_build_directory(command);
    Ok(None)
}

fn package_cache_hint(name: &str, args: &Args<'_>, spec: LeaseSpec) {
    if !args.has("-q")
        && !args.has("--quiet")
        && (!matches!(name, "ccache" | "sccache") || spec.exclusive)
    {
        eprintln!("[Server Hand] {name}: managed package/cache store");
    }
}

fn package_route(name: &str, args: &Args<'_>, context: &Managed) -> Result<Option<File>> {
    if let Some(spec) = package_lease(name, args, context) {
        let guard = lease(&context.cache, spec.key, spec.exclusive)?;
        package_cache_hint(name, args, spec);
        return Ok(Some(guard));
    }
    if matches!(name, "gradle" | "mvn")
        && jvm_store(name, args, context)
        && !args.has("-q")
        && !args.has("--quiet")
    {
        eprintln!("[Server Hand] {name}: shared native JVM store");
    }
    Ok(None)
}

fn route(
    name: &str,
    argv: &[OsString],
    native: &Native,
    command: &mut Command,
) -> Result<Option<File>> {
    let args = Args::new(argv);
    if args.quiet_or_help() {
        return Ok(None);
    }
    let Some(context) = Managed::current() else {
        return Ok(None);
    };
    if name == "cargo" {
        cargo_route(native, &args, &context, command)
    } else {
        package_route(name, &args, &context)
    }
}

fn cache_status() -> Result<()> {
    let context = Managed::current().context("managed Server cache unavailable")?;
    println!(
        "{}",
        cache_ownership::inventory(&context.cache, &context.projects)?
    );
    Ok(())
}

fn cache_prune(argv: &[OsString]) -> Result<()> {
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
            argv.len() == 2,
        )?)?
    );
    Ok(())
}

fn toolchain_diagnostic(name: &str, argv: &[OsString]) -> Result<bool> {
    if name != "briareus-toolchain" {
        return Ok(false);
    }
    if argv == [OsString::from("cache-status")] {
        cache_status()?;
        return Ok(true);
    }
    if argv.first().is_some_and(|word| word == "cache-prune") {
        cache_prune(argv)?;
        return Ok(true);
    }
    Ok(false)
}

fn require_build_ssd() -> Result<()> {
    if env::var_os("BRIAREUS_SERVER_REQUIRE_SEPARATE_CACHE_FS") != Some("1".into()) {
        return Ok(());
    }
    let workspace = PathBuf::from(
        env::var_os("BRIAREUS_SERVER_WORKSPACE")
            .context("build SSD policy requires a workspace")?,
    );
    let cache = PathBuf::from(
        env::var_os("BRIAREUS_SERVER_CACHE_ROOT").context("build SSD policy requires a cache")?,
    );
    ensure!(
        workspace.metadata()?.dev() != cache.metadata()?.dev(),
        "managed build SSD unavailable"
    );
    Ok(())
}

fn run() -> Result<()> {
    let mut args = env::args_os();
    let invocation = PathBuf::from(args.next().context("missing invocation")?);
    let name = invocation
        .file_name()
        .and_then(OsStr::to_str)
        .context("missing tool name")?;
    let argv: Vec<OsString> = args.collect();
    if toolchain_diagnostic(name, &argv)? {
        return Ok(());
    }
    ensure!(TOOLS.contains(&name), "invoke using the original tool name");
    require_build_ssd()?;
    let native = Native::resolve(name)?;
    let mut command = native.command();
    let _guard = route(name, &argv, &native, &mut command)?;
    // Never rewrite stdout, interpolate shell commands or bypass native exec.
    Err(command.args(argv).exec().into())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("[Server Hand] {error}");
        std::process::exit(1);
    }
}
