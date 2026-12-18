//! Offline checks which mirror the static phases of hosted CI before receipt validation.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::{Backend, Mode, ci_plan, hook_paths, require_receipt, run};

const QUALITY: &str = "scripts/quality-native/Cargo.toml";
const ANALYZER: &str = "services/hands/analysis-g/Cargo.toml";
const GATEWAY_WORKFLOW: &str = ".github/workflows/gateway.yaml";
const GATEWAY_FMT: &[&str] = &[
    "services/gateway/Cargo.toml",
    "shared/hand-required/service-discovery/Cargo.toml",
    "shared/oidc-verifier/Cargo.toml",
    "shared/services/catalog/Cargo.toml",
];
const POSTGRES_FMT: &[&str] = &[
    "services/control-panel/api/Cargo.toml",
    "shared/skills-registry/Cargo.toml",
    "services/hands/skills-manager/Cargo.toml",
];

fn fmt(root: &Path, manifest: &str) -> Result<()> {
    run(
        root,
        "cargo",
        &["fmt", "--manifest-path", manifest, "--check"],
    )
}

fn checker_clippy(root: &Path) -> Result<()> {
    let args = [
        "clippy",
        "--locked",
        "--offline",
        "--all-targets",
        "--manifest-path",
        QUALITY,
        "--",
        "-D",
        "warnings",
    ];
    run(root, "cargo", &args)
}

fn first_parent_ratchet(root: &Path) -> Result<()> {
    let status = Command::new(std::env::current_exe()?)
        .current_dir(root)
        .env("CI", "1")
        .arg("--rust-structure-check")
        .stdin(Stdio::null())
        .status()?;
    ensure!(
        status.success(),
        "First-parent Rust structural ratchet failed"
    );
    Ok(())
}

fn matches_path(path: &str, pattern: &str) -> Result<bool> {
    let prefix = pattern.strip_suffix("/**");
    let plain = prefix.unwrap_or(pattern);
    ensure!(
        !plain.is_empty() && !plain.contains(['*', '?', '[', ']', '+', '!']),
        "Unsupported Gateway workflow path selector: {pattern}"
    );
    Ok(match prefix {
        Some(dir) => path.starts_with(dir) && path.as_bytes().get(dir.len()) == Some(&b'/'),
        None => path == plain,
    })
}

fn gateway_selected(model: &Value, paths: &[String]) -> Result<bool> {
    let patterns = model["on"]["push"]["paths"]
        .as_array()
        .context("Gateway push workflow path selectors missing")?;
    let mut selected = false;
    for pattern in patterns {
        let pattern = pattern.as_str().context("Invalid Gateway path selector")?;
        for path in paths {
            selected |= matches_path(path, pattern)?;
        }
    }
    Ok(selected)
}

fn analyzer_selected(plan: &Value, paths: &[String]) -> bool {
    paths
        .iter()
        .any(|path| path.starts_with("services/hands/analysis-g/"))
        || plan["areas"].as_array().is_some_and(|areas| {
            areas
                .iter()
                .any(|area| matches!(area.as_str(), Some("analysis-g" | "analyzer-g")))
        })
}

fn fmt_manifests(root: &Path, paths: &[String]) -> Result<BTreeSet<&'static str>> {
    let plan = ci_plan::plan(root, paths, false)?;
    let full = plan["full"].as_bool().context("Invalid CI full plan")?;
    let postgres = plan["postgres"]
        .as_bool()
        .context("Invalid CI PostgreSQL plan")?;
    let workflow = briareus_compose::read(&root.join(GATEWAY_WORKFLOW))?;
    let mut selected = BTreeSet::from([QUALITY]);
    if full || gateway_selected(&workflow, paths)? {
        selected.extend(GATEWAY_FMT);
    }
    if full || postgres {
        selected.extend(POSTGRES_FMT);
    }
    if full || analyzer_selected(&plan, paths) {
        selected.insert(ANALYZER);
    }
    Ok(selected)
}

fn check_static(root: &Path, paths: &BTreeSet<String>) -> Result<()> {
    first_parent_ratchet(root)?;
    briareus_compose::audit::check_foundation_policy(root)?;
    println!("Hand foundation Watch Paths policy passed.");
    checker_clippy(root)?;
    for manifest in fmt_manifests(root, &paths.iter().cloned().collect::<Vec<_>>())? {
        fmt(root, manifest)?;
    }
    Ok(())
}

fn validate_outgoing(
    required: bool,
    static_checks: impl FnOnce() -> Result<()>,
    receipt: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if required {
        static_checks()?;
        receipt()?;
    }
    Ok(())
}

fn require_current_receipt(
    root: &Path,
    backend: Backend,
    input: &str,
    paths: &BTreeSet<String>,
) -> Result<()> {
    ensure!(
        hook_paths(root, Mode::Push, input)? == *paths,
        "Push inputs changed during validation"
    );
    require_receipt(root, backend).context(
        "Automatic full validation was not run: no approved isolated full-suite runner is configured",
    )
}

pub fn validate(
    root: &Path,
    backend: Backend,
    input: &str,
    paths: &BTreeSet<String>,
) -> Result<()> {
    validate_outgoing(
        !paths.is_empty(),
        || check_static(root, paths),
        || require_current_receipt(root, backend, input, paths),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn push_no_outgoing_skips_static_and_receipt() {
        validate_outgoing(false, || panic!("static ran"), || panic!("receipt queried")).unwrap();
    }

    #[test]
    fn push_static_checks_run_before_receipt() {
        let called = RefCell::new(Vec::new());
        let result = validate_outgoing(
            true,
            || {
                called.borrow_mut().push("static");
                Ok(())
            },
            || {
                called.borrow_mut().push("receipt");
                Err(anyhow::anyhow!("no receipt"))
            },
        );
        assert_eq!(*called.borrow(), ["static", "receipt"]);
        assert!(result.is_err());
    }

    #[test]
    fn push_failed_static_blocks_receipt() {
        let result = validate_outgoing(
            true,
            || Err(anyhow::anyhow!("static failed")),
            || panic!("receipt queried"),
        );
        assert!(result.is_err());
    }

    #[test]
    fn push_gateway_matches_test_paths_and_rejects_unknown_selector() {
        let workflow = json!({"on":{"push":{"paths":["services/gateway/**"]}}});
        assert!(
            gateway_selected(&workflow, &["services/gateway/tests/fixture.rs".into()]).unwrap()
        );
        assert!(
            !gateway_selected(&workflow, &["services/gateway-extra/src/main.rs".into()]).unwrap()
        );
        let unknown = json!({"on":{"push":{"paths":["!services/gateway/**"]}}});
        assert!(gateway_selected(&unknown, &["services/gateway/src/main.rs".into()]).is_err());
    }
}
