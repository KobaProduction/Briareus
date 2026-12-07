//! Native CI orchestration contracts; replaces the Python-only
//! `test_briareus_portable_validation.py` suite without requiring Python/uv.
//! These assertions validate the actual repository workflow, not a copied fixture.
use briareus_compose::parse;
use serde_json::Value;
use std::{fs, path::PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("scripts directory")
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn steps() -> Vec<Value> {
    let source = fs::read_to_string(root().join(".github/workflows/ci.yaml"))
        .expect("Briareus CI workflow must exist");
    let yaml = parse(&source).expect("CI YAML must remain parseable by the native YAML parser");
    yaml["jobs"]["test"]["steps"]
        .as_array()
        .expect("CI test job must contain steps")
        .clone()
}

fn step_index(steps: &[Value], name: &str) -> usize {
    let matches: Vec<_> = steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s["name"] == name)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(matches.len(), 1, "CI needs exactly one `{name}` step");
    matches[0]
}

fn plan_index(steps: &[Value]) -> usize {
    let matches: Vec<_> = steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s["id"] == "plan")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(matches.len(), 1, "CI must have exactly one plan producer");
    matches[0]
}

#[test]
fn native_compose_validation_only_runs_after_source_discovery_and_ci_planning() {
    let steps = steps();
    let discover = step_index(&steps, "Verify Briareus image inputs and Watch Paths");
    let planner = plan_index(&steps);
    let compose = step_index(&steps, "Validate Compose topology without Docker");
    assert!(
        discover < planner,
        "source discovery must finish before the CI plan"
    );
    assert!(
        planner < compose,
        "native Compose validation must use a resolved CI plan"
    );

    let discovery = steps[discover]["run"].as_str().expect("discovery command");
    assert!(
        discovery.contains("--check"),
        "discovery must validate source ownership and generated inputs"
    );
    assert!(
        steps[discover].get("if").is_none(),
        "source discovery must not depend on the plan it precedes"
    );

    let planner_command = steps[planner]["run"].as_str().expect("plan command");
    assert!(
        planner_command.contains("--github-output") && planner_command.contains("$GITHUB_OUTPUT"),
        "the CI planner must publish its computed outputs"
    );
    assert!(
        planner_command.contains("scripts/ci_plan.py") || planner_command.contains("--ci-plan"),
        "the planner must invoke the explicitly owned CI selection implementation"
    );
    let compose_command = steps[compose]["run"].as_str().expect("compose command");
    assert!(compose_command.contains("--locked"));
    assert!(compose_command.contains("scripts/compose-native/Cargo.toml -- --validate"));
    assert_eq!(steps[compose]["if"], "steps.plan.outputs.compose == 'true'");

    // Until the last legacy Python is retired, frozen dependency setup must
    // precede the early discovery that still invokes its Python CLI. After
    // conversion to native Rust this setup is not a requirement of Compose.
    let setup_uv = steps.iter().position(|s| {
        s["uses"]
            .as_str()
            .is_some_and(|s| s.starts_with("astral-sh/setup-uv@"))
    });
    let uv_sync = steps.iter().position(|s| {
        s["run"]
            .as_str()
            .is_some_and(|s| s.starts_with("uv sync --frozen"))
    });
    if let Some(sync) = uv_sync {
        let setup = setup_uv.expect("uv sync needs setup-uv first");
        assert!(setup < sync && sync < discover);
        assert!(steps[setup].get("if").is_none());
        assert!(steps[sync].get("if").is_none());
    }
}

#[test]
fn native_compose_renderer_is_formatted_linted_tested_and_checked_before_planning() {
    let steps = steps();
    let index = step_index(&steps, "Validate native Compose renderer");
    let command = steps[index]["run"]
        .as_str()
        .expect("native Compose renderer run command");
    let manifest = "scripts/compose-native/Cargo.toml";
    for required in [
        "cargo fmt",
        "cargo clippy",
        "cargo test --locked",
        "cargo run --locked",
        "-- --check",
    ] {
        assert!(
            command.contains(required),
            "missing native contract command: {required}"
        );
    }
    assert_eq!(
        command.matches(manifest).count(),
        4,
        "each native invocation must own its manifest"
    );
    assert!(index < plan_index(&steps));
    assert!(
        steps[index].get("if").is_none(),
        "native renderer cannot wait for the plan"
    );
}
