use briareus_compose::audit::{Changes, Owner, audit, owners, read_changes};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

const API: &str = "services/control-panel/api";
const HAND: &str = "services/hands/serena";
const ENGINE: &str = "external/providers/serena";
const SHARED: &str = "shared/hand-required/hand-core";
const HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn set(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|s| (*s).into()).collect()
}
fn fixture_owners() -> BTreeMap<String, Owner> {
    [API, HAND, ENGINE]
        .into_iter()
        .map(|name| {
            let dependencies = if name == ENGINE {
                set(&[name])
            } else {
                set(&[name, SHARED])
            };
            (
                name.into(),
                Owner {
                    directory: name.into(),
                    dependencies,
                    watch_inputs: None,
                },
            )
        })
        .collect()
}
fn changes(net: &[&str], introduced: &[&str]) -> Changes {
    Changes {
        base: "a".repeat(40),
        head: HEAD.into(),
        net: set(net),
        introduced: set(introduced),
    }
}
fn app(owner: &str) -> Value {
    json!({"uuid":owner,"name":owner,"git_repository":"KobaProduction/Briareus",
        "git_branch":"v1","base_directory":format!("/{owner}"),
        "watch_paths":format!("{owner}/**"),"docker_compose_location":"/docker-compose.coolify.yaml",
        "environment_id":15,"destination_id":9,"is_auto_deploy_enabled":true})
}
fn snapshot() -> Value {
    json!({"inventory_complete":true,"applications":[app(API),app(HAND),app(ENGINE)],
        "histories":{},"runtimes":{}})
}
fn history(webhook: bool, status: &str) -> Value {
    json!({"complete":true,"deployments":[{"commit":HEAD,"is_webhook":webhook,"is_api":!webhook,"status":status}]})
}
fn row<'a>(report: &'a Value, owner: &str) -> &'a Value {
    report["applications"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["uuid"] == owner)
        .unwrap()
}
fn includes(row: &Value, key: &str, item: &str) -> bool {
    row[key].as_array().unwrap().contains(&json!(item))
}
fn run(data: Value, changes: Changes) -> Value {
    audit(data, &fixture_owners(), &changes).unwrap()
}

#[test]
fn independent_owner_and_engine_watches() {
    for name in [API, HAND, ENGINE] {
        let path = format!("{name}/Dockerfile");
        let report = run(snapshot(), changes(&[&path], &[&path]));
        for other in [API, HAND, ENGINE] {
            assert_eq!(row(&report, other)["net_owner_change"], other == name);
        }
    }
}
#[test]
fn docs_only_manual_and_unexpected_webhook() {
    let mut s = snapshot();
    s["histories"][HAND] = history(true, "finished");
    s["histories"][ENGINE] = history(false, "finished");
    let r = run(s, changes(&["docs/readme.md"], &["docs/readme.md"]));
    assert!(includes(row(&r, HAND), "errors", "unexpected_webhook"));
    assert_eq!(row(&r, ENGINE)["errors"], json!([]));
    assert_eq!(r["error_count"], 1);
}
#[test]
fn shared_consumers_are_not_watchers() {
    let r = run(
        snapshot(),
        changes(
            &["shared/hand-required/hand-core/src/lib.rs"],
            &["shared/hand-required/hand-core/src/lib.rs"],
        ),
    );
    for name in [API, HAND, ENGINE] {
        assert_eq!(
            row(&r, name)["dependency_consumer_candidate"],
            name != ENGINE
        );
        assert_eq!(row(&r, name)["net_owner_change"], false);
    }
}
#[test]
fn multi_owner_and_range_only_matches() {
    let mut s = snapshot();
    s["histories"][HAND] = history(true, "finished");
    let r = run(s, multi_owner_changes());
    assert_hand_reason(&r, "unverified", "range_only_watch_match");
    assert_eq!(row(&r, HAND)["errors"], json!([]));
    assert_eq!(row(&r, API)["net_owner_change"], true);
    assert_eq!(row(&r, ENGINE)["net_owner_change"], true);
}

fn multi_owner_changes() -> Changes {
    changes(
        &[
            "services/control-panel/api/a",
            "external/providers/serena/a",
        ],
        &[
            "services/control-panel/api/a",
            "external/providers/serena/a",
            "services/hands/serena/a",
        ],
    )
}

fn assert_hand_reason(report: &Value, key: &str, reason: &str) {
    assert!(includes(row(report, HAND), key, reason), "{key}: {reason}");
}

#[test]
fn invalid_configuration_duplicate_owner_and_external_repository() {
    let r = run(invalid_configuration(), changes(&[], &[]));
    assert_eq!(r["excluded_other_repositories"], 1);
    assert_eq!(
        row(&r, HAND)["errors"],
        json!(["wrong_branch", "wrong_watch_paths"])
    );
    let second = row(&r, "second");
    assert!(includes(second, "errors", "duplicate_owner_on_destination"));
    assert!(includes(second, "errors", "auto_deploy_disabled"));
    assert!(includes(
        row(&r, ENGINE),
        "errors",
        "wrong_compose_location"
    ));
}

fn invalid_configuration() -> Value {
    let mut h = app(HAND);
    h["git_branch"] = json!("other");
    h["watch_paths"] = json!("services/**");
    let mut second = app(HAND);
    second["uuid"] = json!("second");
    second["is_auto_deploy_enabled"] = json!(false);
    let mut e = app(ENGINE);
    e["docker_compose_location"] = json!("/compose.yaml");
    let mut external = app(API);
    external["git_repository"] = json!("other/project");
    json!({"applications":[h,second,e,external]})
}

#[test]
fn explicit_scope_detects_wrong_repo_and_missing_app() {
    let mut s = snapshot();
    s["selected_application_ids"] = json!([HAND]);
    s["applications"][1]["git_repository"] = json!("wrong/repo");
    let r = run(s.clone(), changes(&[], &[]));
    assert!(includes(row(&r, HAND), "errors", "wrong_repository"));
    s["selected_application_ids"] = json!(["absent"]);
    assert!(audit(s, &fixture_owners(), &changes(&[], &[])).is_err());
}
#[test]
fn incomplete_history_and_auto_deploy_remain_unknown() {
    let mut s = snapshot();
    s["histories"][HAND] = json!({"complete":false,"deployments":[]});
    let r = run(s.clone(), hand_path_changes());
    assert_hand_reason(&r, "unverified", "expected_webhook_not_verified");
    s["histories"][HAND]["complete"] = json!(true);
    let r = run(s.clone(), hand_path_changes());
    assert_hand_reason(&r, "errors", "missing_expected_webhook");
    s["applications"][1]["is_auto_deploy_enabled"] = Value::Null;
    let r = run(s, hand_path_changes());
    assert_hand_reason(&r, "unverified", "auto_deploy_unverified");
    assert_eq!(row(&r, HAND)["errors"], json!([]));
}

fn hand_path_changes() -> Changes {
    changes(&["services/hands/serena/a"], &["services/hands/serena/a"])
}

#[test]
fn unfinished_expected_deployment_not_accepted() {
    let mut s = snapshot();
    s["histories"][HAND] = history(true, "in_progress");
    let r = run(
        s,
        changes(&["services/hands/serena/a"], &["services/hands/serena/a"]),
    );
    assert!(includes(
        row(&r, HAND),
        "unverified",
        "expected_deployment_not_finished"
    ));
    assert!(includes(
        row(&r, HAND),
        "unverified",
        "runtime_identity_unverified"
    ));
}
fn runtime_revision(revision: Value, id: &str) -> Value {
    let path = "services/hands/serena/src/main.rs";
    let mut s = snapshot();
    s["histories"][HAND] = history(true, "finished");
    s["runtimes"][HAND] = json!({
        "window_verified":true,
        "before":[{"container_id":"c","image_id":"i"}],
        "after":[{"container_id":id,"image_id":"i","revision":revision}]
    });
    let r = run(s, changes(&[path], &[path]));
    row(&r, HAND).clone()
}

#[test]
fn finished_webhook_alone_cannot_attest_to_running_revision() {
    for id in ["c", "replacement"] {
        let absent = runtime_revision(Value::Null, id);
        assert!(includes(
            &absent,
            "unverified",
            "expected_runtime_revision_unverified"
        ));
        let wrong = runtime_revision(json!("a".repeat(40)), id);
        assert!(includes(&wrong, "errors", "unexpected_runtime_revision"));
        let correct = runtime_revision(json!(HEAD), id);
        assert_eq!(correct["errors"], json!([]));
        assert_eq!(correct["unverified"], json!([]));
    }
}

#[test]
fn verified_runtime_identity_and_unaffected_changes() {
    let mut s = snapshot();
    let before = json!([{"container_id":"before","image_id":"same"}]);
    let after = json!([{"container_id":"after","image_id":"same"}]);
    s["runtimes"][HAND] = json!({"before":before,"after":after,"window_verified":true});
    let r = run(s.clone(), changes(&[], &[]));
    assert_hand_reason(&r, "errors", "unaffected_runtime_changed");
    let r = run(s.clone(), hand_path_changes());
    assert_eq!(row(&r, HAND)["errors"], json!([]));
    assert_window_identity(s, before);
}

fn assert_window_identity(mut s: Value, before: Value) {
    s["runtimes"][HAND]["window_verified"] = json!(false);
    let r = run(s.clone(), changes(&[], &[]));
    assert_eq!(row(&r, HAND)["runtime_identity_match"], Value::Null);
    s["runtimes"][HAND]["window_verified"] = json!(true);
    s["runtimes"][HAND]["after"] = before;
    let r = run(s, changes(&[], &[]));
    assert_eq!(row(&r, HAND)["runtime_identity_match"], true);
}

#[test]
fn real_catalog_contains_native_hand_but_not_independently_owned_provider() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source = owners(&root).unwrap();
    assert!(source.contains_key(HAND));
    assert!(!source.contains_key(ENGINE));
    assert!(source[HAND].dependencies.contains(SHARED));
    assert!(
        source[HAND]
            .dependencies
            .contains("shared/hand-required/service-discovery")
    );
}
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "briareus-audit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        let f = Self(p);
        f.initialize_git();
        f.write("docs/readme.md", "base");
        f.write("services/hands/serena/a", "base");
        f
    }

    fn initialize_git(&self) {
        self.git(&["init", "-b", "v1"]);
        self.git(&["config", "user.name", "Fixture"]);
        self.git(&["config", "user.email", "fixture@example.invalid"]);
        self.git(&["config", "commit.gpgsign", "false"]);
        self.git(&[
            "config",
            "core.hooksPath",
            self.0.join(".git/hooks").to_str().unwrap(),
        ]);
    }
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
    fn write(&self, path: &str, data: &str) {
        let p = self.0.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    fn commit(&self, msg: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn merge_selects_already_published_parent_and_rename_includes_both_paths() {
    let f = Fixture::new();
    let (base, head) = published_merge(&f);
    let result = read_changes(&f.0, &base, &head).unwrap();
    assert_eq!(result.net, set(&["docs/readme.md"]));
    assert_eq!(result.net, result.introduced);
    f.write("external/providers/serena/a", "base");
    fs::remove_file(f.0.join("services/hands/serena/a")).unwrap();
    let renamed = f.commit("rename");
    assert_eq!(
        read_changes(&f.0, &head, &renamed).unwrap().net,
        set(&["services/hands/serena/a", "external/providers/serena/a"])
    );
}

fn published_merge(f: &Fixture) -> (String, String) {
    f.commit("base");
    f.git(&["switch", "-c", "documentation"]);
    f.write("docs/readme.md", "docs");
    f.commit("docs");
    f.git(&["switch", "v1"]);
    f.write("services/control-panel/api/a", "published");
    let base = f.commit("published");
    f.git(&["switch", "documentation"]);
    f.git(&["merge", "--no-ff", "-m", "merge", "v1"]);
    let head = f.git(&["rev-parse", "HEAD"]);
    (base, head)
}

#[test]
fn multi_commit_revert_and_dirty_rejection() {
    let f = Fixture::new();
    let base = f.commit("base");
    f.write("services/hands/serena/a", "changed");
    f.commit("change");
    f.write("services/hands/serena/a", "base");
    f.write("docs/readme.md", "new");
    let head = f.commit("restore");
    let c = read_changes(&f.0, &base, &head).unwrap();
    assert_eq!(c.net, set(&["docs/readme.md"]));
    assert!(c.introduced.contains("services/hands/serena/a"));
    f.write("dirty", "not committed");
    assert!(read_changes(&f.0, &base, &head).is_err());
}
#[test]
fn malformed_scope_and_runtime_are_rejected() {
    let mut s = snapshot();
    s["selected_application_ids"] = json!([HAND, HAND]);
    assert!(audit(s, &fixture_owners(), &changes(&[], &[])).is_err());
    let mut s = snapshot();
    s["runtimes"][HAND] = json!({"before":[{"container_id":"same","image_id":"a"},{"container_id":"same","image_id":"b"}],"after":[],"window_verified":true});
    assert!(audit(s, &fixture_owners(), &changes(&[], &[])).is_err());
}
