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
const RUNTIME: &str = "shared/mcp-runtime/src/network.rs";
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
const FILE_CASES: &[(&str, usize)] = &[
    (RUNTIME, 15),
    ("shared/hand-core/Cargo.toml", 14),
    ("shared/service-discovery/src/nested/a.rs", 16),
    ("shared/services/catalog/src/lib.rs", 10),
    ("shared/provider-accounts/src/lib.rs", 6),
    ("shared/contracts/grafana/Cargo.toml", 2),
    ("shared/contracts/skills/src/lib.rs", 3),
    ("shared/services/catalog/src/new.rs", 2),
    ("shared/mcp-runtime/README.md", 0),
    ("shared/mcp-runtime/src/some_secrets/src.rs", 15),
    ("shared/mcp-runtime/src/secrets/case.rs", 0),
    ("shared/mcp-runtime/src/pub.pem", 0),
    ("shared/mcp-runtime/src/dot.env", 15),
    ("docs/operations/README.md", 0),
    ("services/hands/appium/README.md", 1),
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
#[test]
fn current_packages_are_exact_with_no_global_shared_watch() {
    assert_eq!(
        owners()
            .values()
            .filter(|o| o.watch_inputs.is_some())
            .count(),
        16
    );
    for &(path, expected) in FILE_CASES {
        assert_eq!(
            count(Profile::Packaged, &active_foundation_path(path)),
            expected,
            "{path}"
        );
    }
}
#[test]
fn renamed_approved_inputs_have_identical_phase_scoped_membership() {
    for &(old, new) in RENAMES {
        let before = format!("{old}Cargo.toml");
        let after = format!("{new}Cargo.toml");
        let old_count = count(Profile::Packaged, &before);
        let new_count = count(Profile::Packaged, &after);
        assert!(old_count == 0 || new_count == 0);
        let consumers = old_count + new_count;
        assert!(consumers > 0);
        assert_eq!(count(Profile::Relocation, &after), consumers);
        assert_eq!(count(Profile::Relocation, &before), consumers);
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
    let set = |paths: &[&str]| {
        paths
            .iter()
            .map(|p| active_foundation_path(p))
            .collect::<BTreeSet<_>>()
    };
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
    let path = "shared/mcp-runtime/README.md";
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

fn active_foundation_path(path: &str) -> String {
    ["hand-core", "mcp-runtime", "service-discovery"]
        .into_iter()
        .find_map(|package| {
            let from = format!("shared/{package}/");
            let rest = path.strip_prefix(&from)?;
            Some(format!("{}/{rest}", package_location(package)))
        })
        .unwrap_or_else(|| path.to_owned())
}

#[test]
fn positive_folder_rules_are_real_scoped_directories() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut matched = 0;
    for owner in owners().values() {
        let Some(rules) = Rules::from_owner(owner, Profile::Folders) else {
            continue;
        };
        matched += 1;
        for line in rules.text().lines() {
            let dir = line.strip_suffix("/**").expect("folder pattern");
            assert!(root.join(dir).is_dir() && dir.contains('/'));
            assert!(!dir.starts_with('!') && !dir.contains('*'));
        }
    }
    assert_eq!(matched, 16);
}

#[test]
fn folder_rules_preserve_shared_consumer_boundaries() {
    let core = format!("{}/Cargo.toml", package_location("hand-core"));
    let runtime = format!("{}/Cargo.toml", package_location("mcp-runtime"));
    let discovery = format!("{}/Cargo.toml", package_location("service-discovery"));
    assert_eq!(count(Profile::Folders, &core), 14);
    assert_eq!(count(Profile::Folders, &runtime), 15);
    assert_eq!(count(Profile::Folders, &discovery), 16);
    assert_eq!(count(Profile::Folders, "shared/telemetry/Cargo.toml"), 15);
    assert_eq!(
        count(Profile::Folders, "shared/provider-accounts/Cargo.toml"),
        6
    );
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
