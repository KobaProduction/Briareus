//! Offline pre-push checks; integration acceptance is owned by CI.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::{Mode, ci_plan, hook_paths, run, verify_implementation_language};

const QUALITY: &str = "scripts/quality-native/Cargo.toml";
const ANALYZER: &str = "services/hands/analysis-g/Cargo.toml";
const GATEWAY_WORKFLOW: &str = ".github/workflows/gateway.yaml";
const GATEWAY_FMT: &[&str] = &[
    "services/gateway/Cargo.toml",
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
    let mut selected = BTreeSet::new();
    for pattern in patterns {
        let pattern = pattern.as_str().context("Invalid Gateway path selector")?;
        // Only this reviewed test-only exclusion is supported. Preserve mixed pushes.
        if pattern == "!shared/provider-accounts/tests/**" {
            selected.retain(|p: &&str| !p.starts_with("shared/provider-accounts/tests/"));
            continue;
        }
        for path in paths {
            if matches_path(path, pattern)? {
                selected.insert(path.as_str());
            }
        }
    }
    Ok(!selected.is_empty())
}

// Full hosted CI is independent of the affected-owner local formatter.
fn analyzer_selected(root: &Path, paths: &[String]) -> Result<bool> {
    let owner = ANALYZER
        .strip_suffix("/Cargo.toml")
        .expect("Analyzer manifest path");
    let owners = briareus_compose::audit::owners(root)?;
    let source = owners.get(owner).context("Analyzer owner missing")?;
    Ok(paths.iter().any(|path| {
        belongs_to(path, owner)
            || shared_formatter_input(path)
            || source.dependencies.iter().any(|dir| belongs_to(path, dir))
    }))
}

fn belongs_to(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|tail| tail.starts_with('/'))
}

fn shared_formatter_input(path: &str) -> bool {
    matches!(
        path,
        ".rustfmt.toml" | "rustfmt.toml" | "rust-toolchain" | "rust-toolchain.toml"
    )
}

fn discovery_manifest(root: &Path) -> &'static str {
    let grouped = "shared/hand-required/service-discovery/Cargo.toml";
    if root.join(grouped).is_file() {
        grouped
    } else {
        "shared/service-discovery/Cargo.toml"
    }
}

fn format_plan(root: &Path, paths: &[String]) -> Result<(bool, bool)> {
    let plan = ci_plan::plan(root, paths, false)?;
    let full = plan["full"].as_bool().context("Invalid CI full plan")?;
    let postgres = plan["postgres"]
        .as_bool()
        .context("Invalid CI PostgreSQL plan")?;
    Ok((full, postgres))
}

fn fmt_manifests(root: &Path, paths: &[String]) -> Result<BTreeSet<&'static str>> {
    let (full, postgres) = format_plan(root, paths)?;
    let workflow = briareus_compose::read(&root.join(GATEWAY_WORKFLOW))?;
    let mut selected = BTreeSet::from([QUALITY]);
    if full || gateway_selected(&workflow, paths)? {
        selected.extend(GATEWAY_FMT);
        selected.insert(discovery_manifest(root));
    }
    if full || postgres {
        selected.extend(POSTGRES_FMT);
    }
    if analyzer_selected(root, paths)? {
        selected.insert(ANALYZER);
    }
    Ok(selected)
}

fn check_static(root: &Path, paths: &BTreeSet<String>) -> Result<()> {
    verify_implementation_language(root)?;
    crate::marketplace::update(root, true).context(
        "Refresh Skill snapshots with cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --marketplace and include them in the outgoing commit",
    )?;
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
    verify_inputs: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if required {
        static_checks()?;
        verify_inputs()?;
    }
    Ok(())
}

fn verify_push_inputs(root: &Path, input: &str, paths: &BTreeSet<String>) -> Result<()> {
    ensure!(
        hook_paths(root, Mode::Push, input)? == *paths,
        "Push inputs changed during validation"
    );
    Ok(())
}

pub fn validate(root: &Path, input: &str, paths: &BTreeSet<String>) -> Result<()> {
    validate_outgoing(
        !paths.is_empty(),
        || check_static(root, paths),
        || verify_push_inputs(root, input, paths),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn push_no_outgoing_skips_static_and_input_validation() {
        validate_outgoing(
            false,
            || panic!("static ran"),
            || panic!("inputs rechecked"),
        )
        .unwrap();
    }

    #[test]
    fn push_accepts_without_a_full_receipt_after_static_and_inputs_pass() {
        let called = RefCell::new(Vec::new());
        let result = validate_outgoing(
            true,
            || {
                called.borrow_mut().push("static");
                Ok(())
            },
            || {
                called.borrow_mut().push("inputs");
                Ok(())
            },
        );
        assert_eq!(*called.borrow(), ["static", "inputs"]);
        result.unwrap();
    }

    #[test]
    fn push_failed_static_blocks_publication() {
        let result = validate_outgoing(
            true,
            || Err(anyhow::anyhow!("static failed")),
            || panic!("inputs rechecked"),
        );
        assert!(result.is_err());
    }

    #[test]
    fn push_rejects_input_drift_after_static_checks() {
        let result = validate_outgoing(
            true,
            || Ok(()),
            || Err(anyhow::anyhow!("Push inputs changed during validation")),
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

    #[test]
    fn gateway_filters_provider_fixtures_per_file_in_a_mixed_push() {
        let workflow = json!({"on":{"push":{"paths":[
            "shared/provider-accounts/**", "!shared/provider-accounts/tests/**"
        ]}}});
        let mut paths = vec!["shared/provider-accounts/tests/support/ephemeral.rs".into()];
        assert!(!gateway_selected(&workflow, &paths).unwrap());
        paths.push("shared/provider-accounts/src/lib.rs".into());
        assert!(gateway_selected(&workflow, &paths).unwrap());
    }

    fn fixture_root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
    }

    fn selects_analyzer(paths: &[&str]) -> bool {
        let paths = paths
            .iter()
            .map(|path| (*path).to_owned())
            .collect::<Vec<_>>();
        fmt_manifests(fixture_root(), &paths)
            .unwrap()
            .contains(ANALYZER)
    }

    #[test]
    fn push_full_ci_does_not_replace_analyzer_owner_selection() {
        let ordinary_watch = "scripts/compose-native/src/audit.rs";
        assert!(
            ci_plan::plan(fixture_root(), &[ordinary_watch.into()], false).unwrap()["full"]
                .as_bool()
                .unwrap()
        );
        assert!(!selects_analyzer(&[
            ordinary_watch,
            "services/hands/analysis-g-other/src/lib.rs"
        ]));
        assert!(selects_analyzer(&[
            ordinary_watch,
            "services/hands/analysis-g/tests/java_acceptance.rs"
        ]));
        assert!(selects_analyzer(&[ordinary_watch, "rust-toolchain.toml"]));
    }

    #[test]
    fn push_analyzer_packages_remain_checked_in_mixed_full_pushes() {
        let owners = briareus_compose::audit::owners(fixture_root()).unwrap();
        let owner = &owners["services/hands/analysis-g"];
        assert!(!owner.dependencies.is_empty());
        for dependency in &owner.dependencies {
            let input = format!("{dependency}/Cargo.toml");
            assert!(selects_analyzer(&[
                ".github/workflows/full-quality.yaml",
                &input
            ]));
        }
        assert!(!selects_analyzer(&[
            ".github/workflows/full-quality.yaml",
            "services/hands/appium/src/lib.rs"
        ]));
    }
}
