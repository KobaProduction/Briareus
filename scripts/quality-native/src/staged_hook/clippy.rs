use super::{coverage, owners::Plan, snapshot::Snapshot};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const LINTS: [&str; 2] = ["clippy::cognitive_complexity", "clippy::type_complexity"];

fn target(snapshot: &Snapshot) -> Result<PathBuf> {
    let absolute = PathBuf::from(
        std::env::var_os("CARGO_TARGET_DIR")
            .context("Set CARGO_TARGET_DIR to an external build cache")?,
    );
    ensure!(
        absolute.is_absolute(),
        "Staged lint requires an absolute target directory"
    );
    ensure!(
        !absolute.starts_with(&snapshot.view),
        "Cargo cache must be outside staged sources"
    );
    Ok(absolute)
}

const CARGO_FLAGS: &[&str] = &[
    "clippy",
    "--locked",
    "--offline",
    "--all-targets",
    "--message-format=json",
    "--manifest-path",
];
const GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_INDEX_FILE",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
];

pub(super) fn policy(source: &str) -> Result<()> {
    let mut entries = source
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty());
    ensure!(
        entries.next() == Some("cognitive-complexity-threshold = 15")
            && entries.next() == Some("type-complexity-threshold = 150")
            && entries.next().is_none(),
        "Expected staged Clippy cognitive-complexity-threshold = 15, type-complexity-threshold = 150 and no overrides"
    );
    Ok(())
}

pub(super) fn cargo(snapshot: &Snapshot) -> Result<Command> {
    let mut cmd = Command::new("cargo");
    let conf = snapshot.view.join(".githooks");
    policy(&std::fs::read_to_string(conf.join("clippy.toml"))?)?;
    cmd.current_dir(&snapshot.view).env("CLIPPY_CONF_DIR", conf);
    for key in GIT_ENV {
        cmd.env_remove(key);
    }
    cmd.env("CARGO_TARGET_DIR", target(snapshot)?);
    Ok(cmd)
}

fn invocation(snapshot: &Snapshot, plan: &Plan) -> Result<std::process::Output> {
    let mut cmd = cargo(snapshot)?;
    cmd.args(CARGO_FLAGS);
    let workspace = plan.configure(snapshot, &mut cmd)?;
    let output = cmd
        .arg("--")
        .args(LINTS.map(|lint| format!("--force-warn={lint}")))
        .output()
        .context("Run actual cargo clippy")?;
    if let Some(view) = workspace {
        view.finish()?;
    }
    Ok(output)
}

fn required<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .with_context(|| format!("Clippy diagnostic without {field}"))
}

fn diagnostic_files(
    roots: coverage::Roots<'_>,
    event: &Value,
    message: &Value,
) -> Result<BTreeSet<String>> {
    let manifest = Path::new(required(event, "manifest_path")?);
    let owner = manifest.parent().context("Invalid manifest path")?;
    let spans = message["spans"]
        .as_array()
        .context("Clippy diagnostic without spans")?;
    let mut paths = BTreeSet::new();
    for span in spans.iter().filter(|s| s["is_primary"] == true) {
        let name = required(span, "file_name")?;
        if let Some(path) = coverage::locate(roots, owner, Path::new(name))? {
            paths.insert(path);
        }
    }
    ensure!(
        !paths.is_empty(),
        "Cannot map a real Clippy warning to staged sources: {manifest:?}"
    );
    Ok(paths)
}

#[derive(Clone, Copy)]
struct Primary<'a> {
    manifest: &'a Path,
    contract: bool,
}

impl Primary<'_> {
    fn accepts(self, event: &Value) -> bool {
        if event["manifest_path"].as_str().map(Path::new) != Some(self.manifest) {
            return false;
        }
        !self.contract || self.contract_lib_test(event)
    }

    fn contract_lib_test(self, event: &Value) -> bool {
        let expected = self.manifest.with_file_name("src").join("lib.rs");
        event["profile"]["test"] == true
            && event["target"]["kind"] == serde_json::json!(["lib"])
            && event["target"]["src_path"].as_str().map(Path::new) == Some(expected.as_path())
    }
}

#[derive(Default)]
struct Report {
    errors: Vec<String>,
    outside: usize,
    finished: bool,
    covered: coverage::Coverage,
}

impl Report {
    fn event(
        &mut self,
        roots: coverage::Roots<'_>,
        primary: Primary<'_>,
        staged: &BTreeSet<String>,
        event: &Value,
    ) -> Result<()> {
        match event["reason"].as_str() {
            Some("compiler-artifact") if primary.accepts(event) => {
                self.covered.artifact(roots, event, staged)?
            }
            Some("compiler-message") => self.diagnostic(roots, staged, event)?,
            Some("build-finished") => self.finished = event["success"] == true,
            _ => {}
        }
        Ok(())
    }

    fn diagnostic(
        &mut self,
        roots: coverage::Roots<'_>,
        staged: &BTreeSet<String>,
        event: &Value,
    ) -> Result<()> {
        let msg = &event["message"];
        if msg["level"] == "error" {
            self.errors.push(msg["message"].to_string());
        }
        if !LINTS.iter().any(|lint| msg["code"]["code"] == *lint) {
            return Ok(());
        }
        let paths = diagnostic_files(roots, event, msg)?;
        let matched: Vec<_> = paths.intersection(staged).cloned().collect();
        if matched.is_empty() {
            self.outside += 1;
        } else {
            self.errors
                .push(format!("{}: {}", matched.join(", "), msg["message"]));
        }
        Ok(())
    }
}

pub fn check(snapshot: &Snapshot, plan: &Plan, staged: &BTreeSet<String>) -> Result<()> {
    if staged.contains(super::owner_build::SOURCE) {
        super::owner_build::lock(snapshot, &plan.primary)?;
    }
    let output = invocation(snapshot, plan)?;
    let report = report_for(snapshot, plan, staged, &output.stdout)?;
    let detail = report.errors.join("\n");
    command_status(&output, &plan.manifest, &detail)?;
    ensure!(
        report.finished,
        "No successful Cargo build-finished message"
    );
    ensure!(report.errors.is_empty(), "Strict staged Clippy:\n{detail}");
    report.covered.require(staged)?;
    passed(&plan.manifest, staged.len(), report.outside);
    Ok(())
}

fn report_for(
    snapshot: &Snapshot,
    plan: &Plan,
    staged: &BTreeSet<String>,
    bytes: &[u8],
) -> Result<Report> {
    let path = snapshot.view.join(&plan.primary);
    let primary = Primary {
        manifest: &path,
        contract: plan.is_contract(),
    };
    messages(plan.roots(&snapshot.view)?, primary, staged, bytes)
}

fn command_status(output: &std::process::Output, manifest: &Path, detail: &str) -> Result<()> {
    if !output.status.success() {
        bail!(
            "Clippy failed for {}: {}\n{detail}",
            manifest.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn passed(manifest: &Path, count: usize, outside: usize) {
    println!(
        "Clippy {}: {count} staged files compiled; {outside} non-staged complexity diagnostics",
        manifest.display()
    );
}

fn messages(
    roots: coverage::Roots<'_>,
    primary: Primary<'_>,
    staged: &BTreeSet<String>,
    bytes: &[u8],
) -> Result<Report> {
    let mut report = Report::default();
    for line in std::str::from_utf8(bytes)?
        .lines()
        .filter(|l| !l.is_empty())
    {
        let event: Value = serde_json::from_str(line).context("Invalid Cargo JSON diagnostic")?;
        report.event(roots, primary, staged, &event)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn skills_requires_exact_primary_compiled_test_target() {
        let primary = Primary {
            manifest: Path::new("/src/contracts/skills/Cargo.toml"),
            contract: true,
        };
        let mut event = json!({
            "manifest_path": "/src/contracts/skills/Cargo.toml",
            "profile": {"test": true},
            "target": {"kind": ["lib"], "src_path": "/src/contracts/skills/src/lib.rs"}
        });
        assert!(primary.accepts(&event));
        event["profile"]["test"] = json!(false);
        assert!(!primary.accepts(&event));
        event["profile"]["test"] = json!(true);
        event["manifest_path"] = json!("/src/shared/git/Cargo.toml");
        assert!(!primary.accepts(&event));
    }
}
