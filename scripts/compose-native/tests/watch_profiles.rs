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
        assert_eq!(count(Profile::Packaged, path), expected, "{path}");
    }
}
#[test]
fn renamed_approved_inputs_have_identical_phase_scoped_membership() {
    for &(old, new) in RENAMES {
        let before = format!("{old}Cargo.toml");
        let after = format!("{new}Cargo.toml");
        let consumers = count(Profile::Packaged, &before);
        assert_eq!(count(Profile::Relocation, &after), consumers);
        assert_eq!(count(Profile::Relocation, &before), consumers);
        assert_eq!(count(Profile::Packaged, &after), 0);
    }
    let unknown = "shared/hand-required/unrelated/src/lib.rs";
    assert_eq!(count(Profile::Relocation, unknown), 0);
}
fn snapshot(saved: &str) -> Value {
    json!({"selected_application_ids":["fixture"],"inventory_complete":true,
       "applications":[{"uuid":"fixture","name":"Appium","base_directory":format!("/{APPIUM}"),
        "git_repository":"KobaProduction/Briareus","git_branch":"v1","environment_id":1,"destination_id":2,
        "is_auto_deploy_enabled":true,"docker_compose_location":"/docker-compose.coolify.yaml",
        "watch_profile":"packaged","watch_paths":saved}],
        "histories":{"fixture":{"complete":true,"deployments":[]}}})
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
    audit::audit(snapshot(saved), owners(), changes).unwrap()["applications"][0].clone()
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
    let out = audit::audit(snap, owners(), &release(&[path], &[path])).unwrap();
    let r = &out["applications"][0];
    assert!(has(r, "errors", "unexpected_webhook"));
    assert!(has(r, "errors", "unaffected_runtime_changed"));
    assert_eq!(r["dependency_consumer_candidate"], true);
}
