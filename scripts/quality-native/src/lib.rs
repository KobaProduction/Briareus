//! Native Rust quality-policy and receipt owner for Briareus V1.
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

pub const COMMAND: &str = "cargo run --locked --manifest-path scripts/quality-native/Cargo.toml --";
const RECEIPT: &str = "briareus-quality-native.json";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    All,
    Staged,
    Push,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Sqlite,
    Postgresql,
    Both,
}
impl Backend {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "sqlite" => Ok(Self::Sqlite),
            "postgresql" => Ok(Self::Postgresql),
            "both" => Ok(Self::Both),
            _ => bail!("BRIAREUS_TEST_DATABASE_BACKEND must be sqlite, postgresql or both"),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgresql => "postgresql",
            Self::Both => "both",
        }
    }
    fn requires_postgres(self) -> bool {
        matches!(self, Self::Postgresql | Self::Both)
    }
    fn key(self) -> String {
        format!("tests_{}", self.name())
    }
}

fn checked(output: Output, command: &str) -> Result<Vec<u8>> {
    ensure!(
        output.status.success(),
        "{command} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}
pub fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    checked(
        Command::new("git").current_dir(root).args(args).output()?,
        "git",
    )
}
pub fn git_text(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(root, args)?)?
        .trim_end_matches(['\n', '\r'])
        .to_owned())
}
pub fn root() -> Result<PathBuf> {
    Ok(PathBuf::from(git_text(
        &std::env::current_dir()?,
        &["rev-parse", "--show-toplevel"],
    )?))
}

fn paths(bytes: &[u8]) -> Result<BTreeSet<String>> {
    bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| Ok(std::str::from_utf8(s)?.to_owned()))
        .collect()
}
pub fn inputs(root: &Path) -> Result<BTreeSet<String>> {
    paths(&git(
        root,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    )?)
}
pub fn fingerprint(root: &Path) -> Result<String> {
    let mut sha = Sha256::new();
    sha.update(b"briareus-native-quality-v1\0");
    let index = git(root, &["ls-files", "--stage", "-z"])?;
    sha.update((index.len() as u64).to_le_bytes());
    sha.update(index);
    for name in inputs(root)? {
        hash_source(&mut sha, root, &name)?;
    }
    Ok(format!("{:x}", sha.finalize()))
}

fn hash_source(sha: &mut Sha256, root: &Path, name: &str) -> Result<()> {
    validate_source_path(name)?;
    sha.update((name.len() as u64).to_le_bytes());
    sha.update(name.as_bytes());
    let path = root.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!("Symlink source is not supported by the native quality receipt: {name}");
        }
        Ok(meta) if meta.is_file() => hash_file(sha, &path, name, meta.len())?,
        Ok(_) => bail!("Unsupported tracked source type: {name}"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => sha.update(b"M"),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn validate_source_path(name: &str) -> Result<()> {
    ensure!(
        Path::new(name)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_))),
        "Invalid source path in Git index"
    );
    Ok(())
}

fn hash_file(sha: &mut Sha256, path: &Path, name: &str, len: u64) -> Result<()> {
    sha.update(b"F");
    sha.update(len.to_le_bytes());
    let mut file = fs::File::open(path)?;
    let mut buffer = [0; 65536];
    let mut count = 0u64;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        sha.update(&buffer[..n]);
    }
    ensure!(count == len, "Source changed while hashing: {name}");
    Ok(())
}

fn zeros(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b == b'0')
}
pub fn hook_paths(root: &Path, mode: Mode, stdin: &str) -> Result<BTreeSet<String>> {
    ensure!(
        git(root, &["diff", "--name-only", "-z"])?.is_empty()
            && git(root, &["ls-files", "--others", "--exclude-standard", "-z"])?.is_empty(),
        "Stage all source changes before validation; working tree differs."
    );
    if mode == Mode::Staged {
        return paths(&git(root, &["diff", "--cached", "--name-only", "-z"])?);
    }
    ensure!(mode == Mode::Push, "Invalid hook mode");
    push_paths(root, stdin)
}

fn push_paths(root: &Path, stdin: &str) -> Result<BTreeSet<String>> {
    ensure!(
        git(root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty(),
        "Push validation requires a clean tracked working tree."
    );
    let head = git_text(root, &["rev-parse", "HEAD"])?;
    let mut changed = BTreeSet::new();
    for line in stdin.lines() {
        changed.extend(push_ref_paths(root, &head, line)?);
    }
    Ok(changed)
}

fn push_ref_paths(root: &Path, head: &str, line: &str) -> Result<BTreeSet<String>> {
    let fields: Vec<_> = line.split_whitespace().collect();
    let [_, local, _, remote] = fields.as_slice() else {
        bail!("Malformed pre-push ref input");
    };
    if zeros(local) {
        return Ok(BTreeSet::new());
    }
    ensure!(
        *local == head,
        "Check out the outgoing commit before push validation."
    );
    if zeros(remote) {
        // Creating a branch must run static validation, even with no diff.
        return Ok(BTreeSet::from(["scripts/quality-native/Cargo.toml".into()]));
    }
    remote_diff_paths(root, remote, local)
}

fn remote_diff_paths(root: &Path, remote: &str, local: &str) -> Result<BTreeSet<String>> {
    ensure!(
        matches!(remote.len(), 40 | 64) && remote.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid remote commit in pre-push input"
    );
    paths(&git(
        root,
        &["diff", "--name-only", "-z", remote, local, "--"],
    )?)
}

pub fn receipt_path(root: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git_text(root, &["rev-parse", "--absolute-git-dir"])?).join(RECEIPT))
}
pub fn receipts(root: &Path) -> Result<BTreeMap<String, String>> {
    match fs::read(receipt_path(root)?) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).context("Invalid native quality receipt")?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}
pub fn require_receipt(root: &Path, backend: Backend) -> Result<()> {
    let before = fingerprint(root)?;
    let saved = receipts(root)?;
    ensure!(
        saved.get("static") == Some(&before) && saved.get(&backend.key()) == Some(&before),
        "Run the complete suite for the selected database backend: {COMMAND} --all --tests"
    );
    ensure!(
        fingerprint(root)? == before,
        "Source changed during validation"
    );
    Ok(())
}
pub fn record(root: &Path, before: &str, backend: Backend, tests: bool) -> Result<()> {
    ensure!(
        fingerprint(root)? == before,
        "Source changed during validation; results were not recorded."
    );
    let mut saved = receipts(root)?;
    saved.insert("static".into(), before.into());
    if tests {
        saved.insert(backend.key(), before.into());
    }
    persist_receipts(root, before, &saved)
}

fn persist_receipts(root: &Path, before: &str, saved: &BTreeMap<String, String>) -> Result<()> {
    let path = receipt_path(root)?;
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().context("Receipt parent missing")?)?;
    tmp.write_all(&serde_json::to_vec(saved)?)?;
    tmp.as_file().sync_all()?;
    ensure!(
        fingerprint(root)? == before,
        "Source changed before receipt publication"
    );
    tmp.persist(path)?;
    Ok(())
}

pub fn run(root: &Path, program: &str, args: &[&str]) -> Result<()> {
    run_with_env(root, program, args, &[])
}

fn run_with_env(root: &Path, program: &str, args: &[&str], env: &[(&str, PathBuf)]) -> Result<()> {
    println!("> {program} {}", args.join(" "));
    std::io::stdout().flush()?;
    let status = Command::new(program)
        .current_dir(root)
        .args(args)
        .envs(env.iter().map(|(key, value)| (*key, value)))
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("Start {program}"))?;
    ensure!(status.success(), "{program} exited with {status}");
    Ok(())
}

fn cargo(root: &Path, action: &str, manifest: &str, extra: &[&str]) -> Result<()> {
    let mut args = vec![action, "--locked", "--manifest-path", manifest];
    args.extend_from_slice(extra);
    run(root, "cargo", &args)
}
pub fn native_checks(root: &Path, manifest: &str) -> Result<()> {
    run(
        root,
        "cargo",
        &["fmt", "--manifest-path", manifest, "--check"],
    )?;
    cargo(
        root,
        "clippy",
        manifest,
        &["--all-targets", "--", "-D", "warnings"],
    )?;
    cargo(root, "test", manifest, &[])
}

fn forbidden_python_source_or_manifest(path: &str) -> bool {
    let Some(name) = Path::new(path).file_name().and_then(|part| part.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    name.ends_with(".py")
        || name.ends_with(".pyi")
        || name.ends_with(".pyx")
        || name.ends_with(".ipynb")
        || is_python_config(&name)
        || name == "requirements.txt"
        || (name.starts_with("requirements-") && name.ends_with(".txt"))
}

fn is_python_config(name: &str) -> bool {
    matches!(
        name,
        "pyproject.toml"
            | "uv.lock"
            | "uv.toml"
            | "ruff.toml"
            | ".ruff.toml"
            | "mypy.ini"
            | ".mypy.ini"
            | "pytest.ini"
            | "tox.ini"
            | "pipfile"
            | "pipfile.lock"
            | "poetry.lock"
            | "setup.cfg"
            | ".python-version"
    )
}

pub fn verify_implementation_language(root: &Path) -> Result<()> {
    let owned_python: Vec<_> = inputs(root)?
        .into_iter()
        .filter(|name| forbidden_python_source_or_manifest(name))
        .collect();
    ensure!(
        owned_python.is_empty(),
        "Briareus V1 must not contain Python source or packaging inputs: {}",
        owned_python.join(", ")
    );
    Ok(())
}

pub fn static_checks(root: &Path) -> Result<()> {
    verify_implementation_language(root)?;
    rust_structure::check(root)?;
    native_checks(root, "scripts/quality-native/Cargo.toml")
}
const API_MANIFEST: &str = "services/control-panel/api/Cargo.toml";
const POSTGRES_ARGS: &[&str] = &["--test", "native_postgres", "--", "--ignored"];

// The native aggregate runs actual service processes. Build every required
// executable before starting it, independent of incidental target artifacts.
#[derive(Clone, Copy)]
struct RuntimeFixture {
    manifest: &'static str,
    binary: &'static str,
    variable: &'static str,
}

const RUNTIME_FIXTURES: &[RuntimeFixture] = &[
    RuntimeFixture {
        manifest: "services/gateway/Cargo.toml",
        binary: "briareus-gateway",
        variable: "BRIAREUS_TEST_GATEWAY_BINARY",
    },
    RuntimeFixture {
        manifest: API_MANIFEST,
        binary: "briareus-control-panel-api",
        variable: "BRIAREUS_TEST_API_BINARY",
    },
    RuntimeFixture {
        manifest: "services/hands/svc/gitlab/Cargo.toml",
        binary: "briareus-gitlab",
        variable: "BRIAREUS_TEST_GITLAB_BINARY",
    },
    RuntimeFixture {
        manifest: "services/hands/server/Cargo.toml",
        binary: "briareus-server",
        variable: "BRIAREUS_TEST_SERVER_BINARY",
    },
];

fn fixture_executable(output: &[u8], binary: &str) -> Result<PathBuf> {
    let mut paths = BTreeSet::new();
    for line in String::from_utf8_lossy(output).lines() {
        let message: serde_json::Value =
            serde_json::from_str(line).context("Invalid Cargo build message")?;
        if message["reason"] == "compiler-artifact"
            && message["target"]["name"] == binary
            && let Some(path) = message["executable"].as_str()
        {
            paths.insert(PathBuf::from(path));
        }
    }
    ensure!(
        paths.len() == 1,
        "Cargo did not identify one executable for {binary}"
    );
    Ok(paths.pop_first().expect("checked one executable"))
}

fn build_runtime_fixture(root: &Path, fixture: RuntimeFixture) -> Result<PathBuf> {
    let args = fixture_build_args(fixture);
    println!("> cargo {}", args.join(" "));
    std::io::stdout().flush()?;
    let output = Command::new("cargo")
        .current_dir(root)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("Build native runtime fixture")?;
    let bytes = checked(output, fixture.binary)?;
    // Cargo supplies the actual artifact location. Do not guess its target
    // directory or disable the Server toolchain/cache decorator.
    fixture_executable(&bytes, fixture.binary)
}

fn fixture_build_args(fixture: RuntimeFixture) -> [&'static str; 7] {
    [
        "build",
        "--locked",
        "--manifest-path",
        fixture.manifest,
        "--bin",
        fixture.binary,
        "--message-format=json-render-diagnostics",
    ]
}

fn native_runtime_contracts_with(
    root: &Path,
    mut build: impl FnMut(&Path, RuntimeFixture) -> Result<PathBuf>,
    run_contracts: impl FnOnce(&Path, &[(&str, PathBuf)]) -> Result<()>,
) -> Result<()> {
    let mut env = Vec::new();
    for fixture in RUNTIME_FIXTURES {
        let binary = build(root, *fixture)?;
        ensure!(
            binary.is_absolute() && binary.is_file(),
            "Native runtime fixture missing: {}",
            fixture.binary
        );
        env.push((fixture.variable, binary));
    }
    run_contracts(root, &env)
}

fn native_runtime_contracts(root: &Path) -> Result<()> {
    native_runtime_contracts_with(root, build_runtime_fixture, |root, env| {
        // Browser/persistence and the native Hand relay are separate contracts.
        runtime_contract(root, &["--test", "native_control_panel_runtime"], env)?;
        runtime_contract(
            root,
            &[
                "--lib",
                "native_hands::real_server_and_gitlab_hands_preserve_native_tools_across_gateway_restart",
            ],
            env,
        )
    })
}

fn runtime_contract(root: &Path, selector: &[&str], env: &[(&str, PathBuf)]) -> Result<()> {
    let args = &[
        "test",
        "--locked",
        "--manifest-path",
        "services/gateway/Cargo.toml",
    ][..];
    let mut command = args.to_vec();
    command.extend_from_slice(selector);
    command.extend(["--", "--ignored", "--nocapture"]);
    run_with_env(root, "cargo", &command, env)
}

fn api_database_checks(root: &Path, backend: Backend) -> Result<()> {
    native_checks(root, API_MANIFEST)?;
    if backend.requires_postgres() {
        cargo(root, "test", API_MANIFEST, POSTGRES_ARGS)?;
    }
    Ok(())
}

fn project_artifact_checks(root: &Path) -> Result<()> {
    native_validation::check_docs(root)?;
    marketplace::update(root, true)?;
    native_checks(root, "scripts/brand-native/Cargo.toml")?;
    cargo(
        root,
        "run",
        "scripts/brand-native/Cargo.toml",
        &["--", "frontend", "--check"],
    )?;
    native_checks(root, "scripts/local-native/Cargo.toml")?;
    let compose = "scripts/compose-native/Cargo.toml";
    briareus_compose::catalog::check(root)?;
    cargo(root, "test", compose, &[])?;
    cargo(root, "run", compose, &["--", "--check"])?;
    native_validation::validate_locks(root)?;
    cargo(root, "run", compose, &["--", "--validate"])
}

fn postgres_fixture_bin() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("BRIAREUS_TEST_PG_BIN_DIR") {
        return postgres_fixture_tools(PathBuf::from(path));
    }
    let output = Command::new("pg_config").arg("--bindir").output()
        .context("Full suite requires disposable PostgreSQL tools: install PostgreSQL server/client or set BRIAREUS_TEST_PG_BIN_DIR to their bin directory")?;
    ensure!(
        output.status.success(),
        "pg_config --bindir failed; set BRIAREUS_TEST_PG_BIN_DIR"
    );
    postgres_fixture_tools(PathBuf::from(String::from_utf8(output.stdout)?.trim()))
}

fn postgres_fixture_tools(bin: PathBuf) -> Result<PathBuf> {
    ensure!(
        bin.is_absolute(),
        "BRIAREUS_TEST_PG_BIN_DIR must be absolute"
    );
    for tool in ["initdb", "pg_ctl", "postgres", "psql"] {
        check_postgres_fixture_tool(&bin.join(tool), tool)?;
    }
    Ok(bin)
}

fn check_postgres_fixture_tool(file: &Path, tool: &str) -> Result<()> {
    ensure!(
        file.is_file(),
        "Disposable PostgreSQL fixture requires {} (missing {}). Install PostgreSQL server/client or set BRIAREUS_TEST_PG_BIN_DIR",
        tool,
        file.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            file.metadata()?.permissions().mode() & 0o111 != 0,
            "Disposable PostgreSQL tool is not executable: {}",
            file.display()
        );
    }
    Ok(())
}

pub fn full_tests(root: &Path, backend: Backend) -> Result<()> {
    // Gateway native relay needs disposable PostgreSQL in every database mode.
    // Fail before expensive builds rather than during the final runtime test.
    let _pg_bin = postgres_fixture_bin()?;
    project_artifact_checks(root)?;
    native_runtime_contracts(root)?;
    // Shared Deny/Ask/Allow admission applies independently of provider rules.
    native_checks(root, "shared/tool-permissions/Cargo.toml")?;
    api_database_checks(root, backend)?;
    // Provider-owned encrypted accounts are part of the production authorization boundary.
    native_checks(root, "shared/provider-accounts/Cargo.toml")?;
    native_checks(root, "shared/skills-registry/Cargo.toml")?;
    native_checks(root, "services/hands/skills-manager/Cargo.toml")?;
    let ui = root.join("services/control-panel/ui");
    run(&ui, "bun", &["install", "--frozen-lockfile", "--no-save"])?;
    run(&ui, "bun", &["run", "--smol", "build"])?;
    run(&ui, "bun", &["test"])?;
    Ok(())
}

pub fn validate(root: &Path, backend: Backend, tests: bool) -> Result<()> {
    validate_with(root, backend, tests, static_checks, full_tests)
}

fn validate_with(
    root: &Path,
    backend: Backend,
    tests: bool,
    static_check: impl FnOnce(&Path) -> Result<()>,
    complete_tests: impl FnOnce(&Path, Backend) -> Result<()>,
) -> Result<()> {
    let before = fingerprint(root)?;
    let saved = receipts(root)?;
    if saved.get("static") != Some(&before) {
        static_check(root)?;
    }
    if tests && saved.get(&backend.key()) != Some(&before) {
        complete_tests(root, backend)?;
    }
    record(root, &before, backend, tests)
}

pub mod ci_plan;
pub mod marketplace;
pub mod native_validation;
pub mod push_parity;
pub mod rust_structure;

#[cfg(test)]
mod tests;
