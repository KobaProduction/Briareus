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
    let discover = step_index(&steps, "Verify native service catalog and Watch Paths");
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
    assert_source_discovery(&steps[discover]);
    assert_ci_plan_producer(&steps[planner]);
    assert_native_topology_command(&steps[compose]);
    assert_no_retired_python(&steps);
}

fn assert_source_discovery(step: &Value) {
    let command = step["run"].as_str().expect("discovery command");
    assert!(
        command.contains("--catalog-check"),
        "discovery must validate source ownership and generated inputs"
    );
    assert!(
        step.get("if").is_none(),
        "source discovery must not depend on the plan it precedes"
    );
}

fn assert_ci_plan_producer(step: &Value) {
    let command = step["run"].as_str().expect("plan command");
    assert!(
        command.contains("--github-output") && command.contains("$GITHUB_OUTPUT"),
        "the CI planner must publish its computed outputs"
    );
    assert!(
        command.contains("--ci-plan"),
        "the planner must invoke the explicitly owned CI selection implementation"
    );
}

fn assert_native_topology_command(step: &Value) {
    let command = step["run"].as_str().expect("compose command");
    assert!(command.contains("--locked"));
    assert!(command.contains("scripts/compose-native/Cargo.toml -- --validate"));
    assert_eq!(step["if"], "steps.plan.outputs.compose == 'true'");
}

fn assert_no_retired_python(steps: &[Value]) {
    for step in steps {
        let uses = step["uses"].as_str().unwrap_or_default();
        let run = step["run"].as_str().unwrap_or_default();
        assert!(!uses.starts_with("astral-sh/setup-uv@"));
        for forbidden in [
            "uv sync",
            "uv run",
            "ruff check",
            "mypy ",
            "pytest",
            "python3 ",
        ] {
            assert!(!run.contains(forbidden), "retired Python step: {forbidden}");
        }
    }
}

#[test]
fn native_compose_renderer_is_formatted_linted_tested_and_checked_before_planning() {
    let steps = steps();
    let index = step_index(&steps, "Validate native Compose renderer");
    let command = steps[index]["run"]
        .as_str()
        .expect("native Compose renderer run command");
    assert_native_renderer_command(command);
    assert!(index < plan_index(&steps));
    assert!(
        steps[index].get("if").is_none(),
        "native renderer cannot wait for the plan"
    );
}

fn assert_native_renderer_command(command: &str) {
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
        command.matches("scripts/compose-native/Cargo.toml").count(),
        4,
        "each native invocation must own its manifest"
    );
}

fn workflow(file: &str) -> Value {
    let source =
        fs::read_to_string(root().join(".github/workflows").join(file)).expect("workflow source");
    parse(&source).expect("native workflow YAML must parse")
}

fn workflow_paths(workflow: &Value, event: &str) -> Vec<String> {
    workflow["on"][event]["paths"]
        .as_array()
        .expect("path-scoped workflow")
        .iter()
        .map(|path| path.as_str().expect("path selector").to_owned())
        .collect()
}

fn run_commands(workflow: &Value, job: &str) -> String {
    workflow["jobs"][job]["steps"]
        .as_array()
        .expect("workflow job steps")
        .iter()
        .filter_map(|step| step["run"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_workflow_name(name: &str) {
    assert!(
        name == "CI"
            || name.ends_with(" CI")
            || name.ends_with(" Policy")
            || name.starts_with("Publish "),
        "workflow name must describe its purpose: {name}"
    );
}

fn is_workflow_file(path: &std::path::Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("yaml" | "yml")
    )
}

#[test]
fn workflow_names_describe_validation_or_actual_action() {
    let directory = root().join(".github/workflows");
    let mut names = std::collections::BTreeSet::new();
    for file in fs::read_dir(directory).unwrap() {
        let path = file.unwrap().path();
        if !is_workflow_file(&path) {
            continue;
        }
        let model = workflow(path.file_name().unwrap().to_str().unwrap());
        let name = model["name"].as_str().expect("workflow name");
        assert_workflow_name(name);
        assert!(
            names.insert(name.to_owned()),
            "duplicate workflow name {name}"
        );
    }
}

#[test]
fn server_owner_and_panel_consumer_have_distinct_validation_scope() {
    let owner = workflow("server.yaml");
    let integration = workflow("server-panel-integration.yaml");
    for event in ["push", "pull_request"] {
        let owner_paths = workflow_paths(&owner, event);
        let integration_paths = workflow_paths(&integration, event);
        let panel = "services/control-panel/api/**".to_owned();
        let server = "services/hands/server/**".to_owned();
        assert!(owner_paths.contains(&server));
        assert!(!owner_paths.contains(&panel));
        assert!(integration_paths.contains(&server));
        assert!(integration_paths.contains(&panel));
    }
    let commands = run_commands(&integration, "integration");
    assert!(commands.contains("server_control_panel_admin_integration -- --ignored --exact"));
    assert!(!commands.contains("docker build"));
}

#[test]
fn provider_account_changes_select_provider_owners() {
    for file in [
        "coolify.yaml",
        "waylane.yaml",
        "grafana.yaml",
        "signoz.yaml",
        "source-control.yaml",
        "gateway.yaml",
        "server-panel-integration.yaml",
    ] {
        let model = workflow(file);
        for event in ["push", "pull_request"] {
            assert!(
                workflow_paths(&model, event).contains(&"shared/provider-accounts/**".into()),
                "{file}"
            );
        }
    }
}

#[test]
fn required_check_identifiers_have_real_validation() {
    let ci = workflow("ci.yaml");
    assert_eq!(ci["name"], "CI");
    assert!(ci["jobs"]["test"].is_object());
    assert!(
        run_commands(&ci, "docker")
            .contains("scripts/compose-native/Cargo.toml -- --validate-docker")
    );
}

#[test]
fn grafana_postgres_workflow_selects_current_disposable_tests() {
    let commands = run_commands(&workflow("grafana.yaml"), "grafana-contracts");
    let source =
        fs::read_to_string(root().join("services/hands/observability/grafana/src/policy_store.rs"))
            .unwrap();
    for name in [
        "postgres_forward_upgrade_preserves_policy_and_removes_retired_column",
        "postgres_fresh_install_uses_only_current_schema",
    ] {
        assert!(source.contains(&format!("async fn {name}(")));
        assert!(commands.contains(&format!("policy_store::tests::{name}: test")));
    }
    assert!(commands.contains("policy_store::tests::postgres_ -- --ignored"));
    assert!(!commands.contains("postgres_legacy_transfer_and_independent_policy"));
}

#[test]
fn disposable_postgres_fixtures_select_only_their_actual_consumers() {
    for file in [
        "coolify.yaml",
        "waylane.yaml",
        "source-control.yaml",
        "gateway.yaml",
        "server-panel-integration.yaml",
        "grafana.yaml",
        "signoz.yaml",
        "owner-accounts.yaml",
    ] {
        let model = workflow(file);
        for event in ["push", "pull_request"] {
            check_provider_paths(file, workflow_paths(&model, event));
        }
    }
}

fn check_provider_paths(file: &str, paths: Vec<String>) {
    let rules = paths
        .into_iter()
        .filter(|s| s.contains("shared/provider-accounts/"))
        .collect::<Vec<_>>();
    let mut expected = vec!["shared/provider-accounts/**"];
    if file != "owner-accounts.yaml" {
        expected.push("!shared/provider-accounts/tests/**");
    }
    if matches!(file, "signoz.yaml" | "grafana.yaml" | "waylane.yaml") {
        expected.push("shared/provider-accounts/tests/support/**");
    }
    assert_eq!(rules, expected, "{file}");
}

#[test]
fn dedicated_jobs_follow_real_contract_consumers() {
    let graph = briareus_compose::audit::owners(&root()).unwrap();
    let files = fs::read_dir(root().join(".github/workflows")).unwrap();
    let inputs = files.map(|f| f.unwrap().path());
    for file in inputs.filter(|p| is_workflow_file(p)) {
        let name = file.file_name().unwrap().to_str().unwrap();
        let model = workflow(name);
        for event in ["push", "pull_request"] {
            if !model["on"][event]["paths"].is_array() {
                continue;
            }
            let paths = workflow_paths(&model, event);
            for owner in graph.values() {
                check_owner_inputs(name, owner, &paths);
            }
        }
    }
}

fn check_owner_inputs(file: &str, owner: &briareus_compose::audit::Owner, paths: &[String]) {
    let path = &owner.directory;
    if !paths.contains(&format!("{path}/**")) && !paths.contains(&format!("{path}/src/**")) {
        return;
    }
    for dep in &owner.dependencies {
        if dep.starts_with("shared/") || dep.starts_with("contracts/") {
            assert!(
                paths.contains(&format!("{dep}/**")),
                "{file}: missing {dep} for {path}"
            );
        }
    }
}

#[test]
fn grouped_ci_uses_native_closure_and_no_rename_loss() {
    let select = run_commands(&workflow("select-hands.yaml"), "select");
    assert!(select.contains("--no-renames -z"));
    assert!(select.contains("--example affected_hands"));
    assert!(!select.contains("-- shared/"));
    let owner = workflow("owner-accounts.yaml");
    for event in ["push", "pull_request"] {
        assert!(
            workflow_paths(&owner, event).contains(&"tests/fixtures/provider-extension/**".into())
        );
    }
}

#[test]
fn cargo_cache_is_scoped_to_public_downloads() {
    let path = root().join(".github/actions/cargo-registry/action.yml");
    let action = parse(&fs::read_to_string(path).unwrap()).unwrap();
    let cache = &action["runs"]["steps"][0]["with"];
    let paths = cache["path"].as_str().unwrap().lines().collect::<Vec<_>>();
    assert_eq!(
        paths,
        ["~/.cargo/registry/cache", "~/.cargo/registry/index"]
    );
    let key = cache["key"].as_str().unwrap();
    assert!(key.contains("hashFiles(inputs.lockfiles)") && key.contains("runner.arch"));
    let source_control = run_commands(&workflow("source-control.yaml"), "native-contracts");
    assert!(!source_control.contains("CARGO_TARGET_DIR="));
}

#[test]
fn appium_only_builds_the_image_for_appium_inputs() {
    let model = workflow("appium.yaml");
    let jobs = &model["jobs"];
    assert_eq!(jobs["select"]["with"]["candidates"], "appium");
    let integration = &jobs["appium-contracts"];
    assert_eq!(integration["needs"], "select");
    assert!(integration["if"].is_null());
    let steps = integration["steps"].as_array().unwrap();
    let image = &steps[step_index(steps, "Build native standalone Hand image")];
    assert_eq!(
        image["if"],
        "contains(fromJSON(needs.select.outputs.owners), 'appium')"
    );
    for event in ["push", "pull_request"] {
        let paths = workflow_paths(&model, event);
        assert!(paths.contains(&".github/workflows/select-hands.yaml".into()));
        assert!(paths.contains(&"shared/services/catalog/**".into()));
    }
}
