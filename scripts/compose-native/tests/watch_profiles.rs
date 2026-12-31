use briareus_compose::audit::{
    self, Changes, Owner,
    watch::{Profile, Rules},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::OnceLock,
};
type Owners = BTreeMap<String, Owner>;
const APPIUM: &str = "services/hands/appium";
const RUNTIME: &str = "shared/hand-required/mcp-runtime/src/network.rs";
fn owners() -> &'static Owners {
    static OWNERS: OnceLock<Owners> = OnceLock::new();
    OWNERS.get_or_init(|| {
        audit::owners(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
    })
}
fn count(profile: Profile, path: &str) -> usize {
    owners()
        .values()
        .filter_map(|o| Rules::from_owner(o, profile))
        .filter(|r| r.hits(path))
        .count()
}
const FILE_CASES: &[(&str, bool)] = &[
    (RUNTIME, true),
    ("shared/hand-required/hand-core/Cargo.toml", true),
    (
        "shared/hand-required/service-discovery/src/nested/a.rs",
        true,
    ),
    ("shared/services/catalog/src/lib.rs", true),
    ("shared/provider-accounts/src/lib.rs", true),
    ("contracts/grafana/Cargo.toml", true),
    ("contracts/skills/src/lib.rs", true),
    ("shared/contracts/guidance/src/help.rs", true),
    ("shared/scheduler/Cargo.toml", true),
    ("shared/scheduler/src/schema.sql", true),
    ("shared/scheduler/src/worker.rs", true),
    ("shared/services/catalog/src/new.rs", false),
    ("shared/hand-required/mcp-runtime/README.md", false),
    (
        "shared/hand-required/mcp-runtime/src/some_secrets/src.rs",
        true,
    ),
    (
        "shared/hand-required/mcp-runtime/src/secrets/case.rs",
        false,
    ),
    ("shared/hand-required/mcp-runtime/src/pub.pem", false),
    ("shared/hand-required/mcp-runtime/src/dot.env", true),
    ("docs/operations/README.md", false),
    ("services/hands/appium/README.md", true),
];
const RENAMES: &[(&str, &str)] = &[
    ("shared/mcp-runtime/", "shared/hand-required/mcp-runtime/"),
    (
        "shared/service-discovery/",
        "shared/hand-required/service-discovery/",
    ),
    ("shared/contracts/grafana/", "contracts/grafana/"),
    ("shared/contracts/skills/", "contracts/skills/"),
];
// Independently compare Docker inputs with each owner's transitive Cargo graph.
// Counting consumers alone misses swapped owners and breaks on every new Hand.
fn check_consumers(profile: Profile, path: &str, packaged: bool) {
    for owner in owners().values() {
        let expected = packaged
            && owner.dependencies.iter().any(|dep| {
                path.strip_prefix(dep)
                    .is_some_and(|tail| tail.starts_with('/'))
            });
        let actual = Rules::from_owner(owner, profile).is_some_and(|r| r.hits(path));
        assert_eq!(actual, expected, "{} for {path}", owner.directory);
    }
}
#[test]
fn current_packages_are_exact_with_no_global_shared_watch() {
    for &(path, packaged) in FILE_CASES {
        check_consumers(Profile::Packaged, path, packaged);
    }
}
#[test]
fn renamed_approved_inputs_have_identical_phase_scoped_membership() {
    for &(old, new) in RENAMES {
        let before = format!("{old}Cargo.toml");
        let after = format!("{new}Cargo.toml");
        let consumers = count(Profile::Packaged, &after);
        assert!(consumers > 0, "{after} has no packaged consumers");
        assert_eq!(count(Profile::Relocation, &after), consumers);
        assert_eq!(count(Profile::Relocation, &before), consumers);
        assert_eq!(count(Profile::Packaged, &before), 0);
    }
    let unknown = "shared/hand-required/unrelated/src/lib.rs";
    assert_eq!(count(Profile::Relocation, unknown), 0);
}
fn snapshot(saved: &str) -> Value {
    json!({"selected_application_ids":["fixture"],"inventory_complete":true,
       "applications":[{"uuid":"fixture","name":"Appium","base_directory":format!("/{APPIUM}"),
        "git_repository":"KobaProduction/Briareus","git_branch":"v1","environment_id":1,"destination_id":2,
        "is_auto_deploy_enabled":true,"docker_compose_location":"/docker-compose.coolify.yaml",
        "watch_paths":saved}],
        "histories":{"fixture":{"complete":true,"deployments":[]}}})
}
fn policy() -> Value {
    json!([{"uuid":"fixture","git_repository":"KobaProduction/Briareus","git_branch":"v1",
        "base_directory":format!("/{APPIUM}"),"environment_id":1,"destination_id":2,"profile":"packaged"}])
}
fn checked(snap: Value, changes: &Changes) -> anyhow::Result<Value> {
    audit::audit_with_profiles(snap, owners(), changes, Some(policy()))
}
fn release(net: &[&str], added: &[&str]) -> Changes {
    let set = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect::<BTreeSet<_>>();
    Changes {
        base: "a".repeat(40),
        head: "b".repeat(40),
        net: set(net),
        introduced: set(added),
    }
}
fn row(saved: &str, changes: &Changes) -> Value {
    checked(snapshot(saved), changes).unwrap()["applications"][0].clone()
}
fn has(row: &Value, key: &str, value: &str) -> bool {
    row[key].as_array().unwrap().iter().any(|v| v == value)
}
fn appium_text() -> String {
    Rules::from_owner(&owners()[APPIUM], Profile::Packaged)
        .unwrap()
        .text()
}
#[test]
fn release_requires_enrolled_exact_package_watch_and_correlates_expected_deploy() {
    let rules = appium_text();
    let delta = release(&[RUNTIME], &[RUNTIME]);
    let r = row(&rules, &delta);
    assert_eq!(r["net_owner_change"], false);
    assert_eq!(r["watch_expectation"]["net_match"], true);
    assert!(has(&r, "errors", "missing_expected_webhook"));
    for wrong in [
        format!("{rules}\nshared/**"),
        format!("{APPIUM}/**"),
        rules.lines().rev().collect::<Vec<_>>().join("\n"),
    ] {
        assert!(has(&row(&wrong, &delta), "errors", "wrong_watch_paths"));
    }
    assert!(has(
        &row(&rules, &release(&[], &[RUNTIME])),
        "unverified",
        "range_only_watch_match"
    ));
}
#[test]
fn irrelevant_shared_documents_do_not_mask_unexpected_webhook_or_restart() {
    let mut snap = snapshot(&appium_text());
    snap["histories"]["fixture"]["deployments"] =
        json!([{"commit":"b".repeat(40),"status":"finished","is_webhook":true}]);
    snap["runtimes"] = json!({"fixture":{"before":[{"container_id":"c","image_id":"i"}],"after":[{"container_id":"d","image_id":"j"}],"window_verified":true}});
    let path = "shared/hand-required/mcp-runtime/README.md";
    let out = checked(snap, &release(&[path], &[path])).unwrap();
    let r = &out["applications"][0];
    assert!(has(r, "errors", "unexpected_webhook"));
    assert!(has(r, "errors", "unaffected_runtime_changed"));
    assert_eq!(r["dependency_consumer_candidate"], true);
}

#[test]
fn profiles_are_not_trusted_from_application_data() {
    let mut snap = snapshot(&appium_text());
    snap["applications"][0]["watch_profile"] = json!("packaged");
    let r = audit::audit(snap, owners(), &release(&[], &[])).unwrap();
    assert!(has(&r["applications"][0], "errors", "wrong_watch_paths"));
}

#[test]
fn wrong_duplicate_or_unselected_enrollment_fails_closed() {
    let snap = snapshot(&appium_text());
    let delta = release(&[], &[]);
    for key in [
        "git_repository",
        "git_branch",
        "environment_id",
        "destination_id",
        "base_directory",
        "uuid",
    ] {
        let mut p = policy();
        p[0][key] = json!("other");
        assert!(
            audit::audit_with_profiles(snap.clone(), owners(), &delta, Some(p)).is_err(),
            "{key}"
        );
    }
}

#[test]
fn missing_duplicate_or_unselected_policy_is_rejected() {
    let snap = snapshot(&appium_text());
    let delta = release(&[], &[]);
    assert!(audit::audit_with_profiles(snap.clone(), owners(), &delta, Some(json!([]))).is_err());
    let p = policy()[0].clone();
    assert!(
        audit::audit_with_profiles(snap.clone(), owners(), &delta, Some(json!([p, p]))).is_err()
    );
    let mut unscoped = snap;
    unscoped
        .as_object_mut()
        .unwrap()
        .remove("selected_application_ids");
    assert!(checked(unscoped, &delta).is_err());
}

#[test]
fn literal_line_breaks_are_not_misclassified_as_webhook_matches() {
    let snap = snapshot(&appium_text());
    let delta = release(&["shared/mcp-runtime/src/nested\nfile.rs"], &[]);
    assert!(checked(snap, &delta).is_err());
}

fn folder_rules(owner: &str) -> Rules {
    Rules::from_owner(&owners()[owner], Profile::Folders).unwrap()
}

fn package_location(package: &str) -> String {
    let candidate = format!("shared/hand-required/{package}");
    let owner = &owners()["services/control-panel/api"];
    if owner.dependencies.contains(&candidate) {
        candidate
    } else {
        format!("shared/{package}")
    }
}

#[test]
fn positive_folder_rules_are_real_scoped_directories() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for owner in owners().values() {
        let Some(rules) = Rules::from_owner(owner, Profile::Folders) else {
            continue;
        };
        for line in rules.text().lines() {
            let dir = line.strip_suffix("/**").expect("folder pattern");
            assert!(root.join(dir).is_dir() && dir.contains('/'));
            assert!(!dir.starts_with('!') && !dir.contains('*'));
        }
    }
    check_consumers(
        Profile::Folders,
        "shared/hand-required/service-discovery/Cargo.toml",
        true,
    );
}

#[test]
fn folder_rules_preserve_shared_consumer_boundaries() {
    let core = format!("{}/Cargo.toml", package_location("hand-core"));
    let runtime = format!("{}/Cargo.toml", package_location("mcp-runtime"));
    let discovery = format!("{}/Cargo.toml", package_location("service-discovery"));
    for path in [
        &core[..],
        &runtime,
        &discovery,
        "shared/telemetry/Cargo.toml",
        "shared/provider-accounts/Cargo.toml",
    ] {
        check_consumers(Profile::Folders, path, true);
    }
    assert_eq!(
        count(Profile::Folders, "shared/hand-required-other/src/lib.rs"),
        0
    );
    assert_eq!(count(Profile::Folders, "docs/operations/README.md"), 0);
}

#[test]
fn only_full_consumers_may_use_a_verified_grouped_folder() {
    let api = folder_rules("services/control-panel/api").text();
    let appium = folder_rules(APPIUM).text();
    let gateway = folder_rules("services/gateway").text();
    let grouped = "shared/hand-required/**";
    let moved = package_location("mcp-runtime").contains("/hand-required/");
    assert_eq!(
        api.lines().filter(|line| *line == grouped).count(),
        usize::from(moved)
    );
    assert!(!appium.lines().any(|line| line == grouped));
    assert!(!gateway.lines().any(|line| line == grouped));
    assert!(!appium.contains("hand-core/"));
    assert!(!gateway.contains("mcp-runtime/"));
}

#[test]
fn folder_enrollment_checks_exact_saved_order_and_expected_rule() {
    let rules = folder_rules(APPIUM);
    let path = format!("{}/Cargo.toml", package_location("mcp-runtime"));
    let delta = release(&[&path], &[&path]);
    let mut p = policy();
    p[0]["profile"] = json!("folders");
    let out =
        audit::audit_with_profiles(snapshot(&rules.text()), owners(), &delta, Some(p)).unwrap();
    let r = &out["applications"][0];
    assert!(!has(r, "errors", "wrong_watch_paths"));
    assert_eq!(r["watch_expectation"]["net_match"], true);
    assert!(has(r, "errors", "missing_expected_webhook"));
}

#[test]
fn runtime_redeploys_only_image_and_production_compose_inputs() {
    for owner in owners().values() {
        let path = &owner.directory;
        let rules = Rules::from_owner(owner, Profile::Runtime);
        if matches!(
            path.as_str(),
            "services/dependencies" | "services/providers/chromium"
        ) {
            assert!(rules.is_none());
            continue;
        }
        let rules = rules.unwrap_or_else(|| panic!("missing runtime inputs for {path}"));
        check_owner_paths(path, &rules);
    }
}

fn check_owner_paths(path: &str, rules: &Rules) {
    for name in [
        "Dockerfile",
        "Dockerfile.dockerignore",
        "docker-compose.coolify.yaml",
        "src/main.rs",
    ] {
        assert!(rules.hits(&format!("{path}/{name}")), "{path}/{name}");
    }
    for name in [
        "README.md",
        "tests/wire.rs",
        "docker-compose.local.yaml",
        "docs/setup.md",
    ] {
        assert!(!rules.hits(&format!("{path}/{name}")), "{path}/{name}");
    }
    assert!(!rules.text().lines().any(|s| s == format!("{path}/**")));
}

const RUNTIME_CASES: &[(&str, bool)] = &[
    ("services/hands/svc/github/src/accounts.rs", true),
    (
        "services/hands/infrastructure/waylane/src/accounts.rs",
        true,
    ),
    ("services/hands/svc/fixture-cloud/src/main.rs", true),
    ("shared/provider-accounts/src/adapter.rs", true),
    ("services/control-panel/ui/bun.lock", true),
    ("services/control-panel/ui/nginx.conf.template", true),
    ("services/control-panel/api/migrations/test.sql", true),
    ("services/hands/server/entrypoint.sh", true),
    (
        "services/hands/observability/grafana/upstream-tools.json",
        true,
    ),
    ("shared/provider-accounts/tests/support/ephemeral.rs", false),
    ("shared/provider-accounts/src/lib.rs", true),
    ("shared/hand-required/hand-core/src/telemetry.rs", true),
    ("shared/hand-core/src/telemetry.rs", false),
    ("shared/scheduler/src/worker.rs", true),
    (
        "shared/services/catalog/src/briareus_service_catalog/catalog.json",
        false,
    ),
    ("shared/services/catalog/route-pins.json", false),
    (
        "shared/hand-required/service-discovery/test_support/reader_contracts.rs",
        false,
    ),
    (
        "shared/hand-required/service-discovery/test_support/inventory.rs",
        false,
    ),
    ("services/gateway/test_support/live.rs", false),
    ("contracts/waylane/Cargo.toml", true),
];

#[test]
fn runtime_preserves_actual_consumers_and_owner_assets() {
    for &(path, expected) in RUNTIME_CASES {
        check_consumers(Profile::Runtime, path, expected);
    }
}

#[test]
fn runtime_flags_test_only_webhooks_even_for_direct_owner_changes() {
    let rules = Rules::from_owner(&owners()[APPIUM], Profile::Runtime).unwrap();
    let mut p = policy();
    p[0]["profile"] = json!("runtime");
    let mut snap = snapshot(&rules.text());
    let path = "services/hands/appium/tests/only.rs";
    let delta = release(&[path], &[path]);
    snap["histories"]["fixture"]["deployments"] = json!([{
        "commit":delta.head, "is_webhook":true, "is_api":false, "status":"finished"
    }]);
    let out = audit::audit_with_profiles(snap, owners(), &delta, Some(p)).unwrap();
    let r = &out["applications"][0];
    assert_eq!(r["net_owner_change"], true);
    assert_eq!(r["watch_expectation"]["net_match"], false);
    assert!(has(r, "errors", "unexpected_webhook"));
}

fn ci_consumers(paths: &[&str]) -> BTreeSet<&'static str> {
    owners()
        .values()
        .filter(|o| paths.iter().any(|p| audit::ci::affected(o, p)))
        .map(|o| o.directory.as_str())
        .collect()
}

#[test]
fn mixed_push_keeps_owner_and_only_actual_fixture_consumers() {
    let github = "services/hands/svc/github";
    let paths = [
        "services/hands/svc/github/src/accounts.rs",
        "shared/provider-accounts/tests/support/disposable.rs",
    ];
    let consumers = ci_consumers(&paths);
    assert!(consumers.contains(github));
    assert!(!consumers.contains("services/hands/svc/gitlab"));
    assert!(consumers.contains("services/hands/infrastructure/waylane"));
    assert!(ci_consumers(&["shared/provider-accounts/tests/postgres.rs"]).is_empty());
}

#[test]
fn dedicated_workflows_include_live_guidance_consumers() {
    let hit = ci_consumers(&["shared/contracts/guidance/src/lib.rs"]);
    assert!(hit.contains("services/gateway"));
    assert!(hit.contains("services/hands/svc/github"));
    assert!(!hit.contains("services/control-panel/ui"));
    let catalog = ci_consumers(&["shared/services/catalog/src/lib.rs"]);
    assert_eq!(
        catalog,
        BTreeSet::from(["services/gateway", "services/control-panel/api"])
    );
}

const TEST_PATHS: &[&str] = &[
    "tests/nested.rs",
    "tests.rs",
    "auth_tests.rs",
    "detail_tests/traces.rs",
    "corpus_journal_tests/linked.rs",
    "persistence_tests/admission.rs",
    "acceptance.rs",
    "acceptance/login.rs",
];
const LIVE_PATHS: &[&str] = &[
    "tests_live.rs",
    "unit_tests.rs.bak",
    "notests/runner.rs",
    "acceptance_live.rs",
    "accounts.rs",
];

#[test]
fn rust_runtime_omits_only_proven_test_inputs() {
    for owner in owners().values() {
        let Some(rules) = Rules::from_owner(owner, Profile::Runtime) else {
            continue;
        };
        let ui = owner.directory == "services/control-panel/ui";
        for test in TEST_PATHS {
            let path = format!("{}/src/{test}", owner.directory);
            assert_eq!(rules.hits(&path), ui, "{path}");
        }
        for normal in LIVE_PATHS {
            let path = format!("{}/src/{normal}", owner.directory);
            assert!(rules.hits(&path), "{path}");
        }
    }
}

#[test]
fn test_only_changes_in_shared_sources_do_not_restart_rust_owners() {
    let profile = Profile::Runtime;
    for test in TEST_PATHS {
        let path = format!("shared/hand-required/service-discovery/src/{test}");
        assert_eq!(count(profile, &path), 0, "{path}");
    }
    check_consumers(
        profile,
        "shared/hand-required/service-discovery/src/reader.rs",
        true,
    );
}
