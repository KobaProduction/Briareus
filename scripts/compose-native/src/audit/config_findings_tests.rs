use super::suggestions::{GRAFANA_WATCH, watch_suggestion};
use super::*;

fn grafana_fixture(owner: &str, saved: Option<&str>) -> (Application, BTreeMap<String, Owner>) {
    let mut app = saved_application();
    app.base_directory = format!("/{owner}");
    app.watch_paths = saved.map(str::to_owned);
    app.is_auto_deploy_enabled = Some(true);
    app.environment_id = Some(json!(1));
    app.destination_id = Some(json!(2));
    let source = BTreeMap::from([(
        owner.into(),
        Owner {
            directory: owner.into(),
            dependencies: Paths::from([GRAFANA_CONTRACT.into()]),
            watch_inputs: None,
        },
    )]);
    (app, source)
}

#[test]
fn grafana_suggestions_match_only_the_two_packaged_owners() {
    for owner in GRAFANA_OWNERS {
        let baseline = format!("{owner}/**");
        let (app, mut source) = grafana_fixture(owner, Some(&baseline));
        let suggestion = watch_suggestion(&app, &source, &BTreeSet::new()).unwrap();
        assert_eq!(
            suggestion["ordered_patterns"],
            json!([baseline, GRAFANA_WATCH])
        );
        let dependencies = &mut source.get_mut(owner).unwrap().dependencies;
        dependencies.clear();
        dependencies.insert("contracts/grafana-extra".into());
        assert!(watch_suggestion(&app, &source, &BTreeSet::new()).is_none());
    }
    let (gateway, source) = grafana_fixture("services/gateway", Some("services/gateway/**"));
    assert!(watch_suggestion(&gateway, &source, &BTreeSet::new()).is_none());
}

#[test]
fn missing_or_noncanonical_saved_rules_do_not_emit_replacements() {
    let owner = GRAFANA_OWNERS[0];
    let negative = format!("{owner}/**\n!contracts/grafana/docs/**");
    for saved in [None, Some(""), Some(negative.as_str())] {
        let (app, source) = grafana_fixture(owner, saved);
        let suggestion = watch_suggestion(&app, &source, &BTreeSet::new()).unwrap();
        assert_eq!(suggestion["status"], "manual_review");
        assert!(suggestion.get("ordered_patterns").is_none());
    }
}

#[test]
fn malformed_watch_locations_are_manual() {
    let owner = GRAFANA_OWNERS[0];
    let saved = format!("{owner}/**");
    for bad in [
        json!(""),
        json!(false),
        json!({}),
        json!(1.5),
        json!(0),
        json!(-1),
        json!("1"),
    ] {
        let (mut app, source) = grafana_fixture(owner, Some(&saved));
        app.environment_id = Some(bad.clone());
        assert_manual_watch(&app, &source);
        app.environment_id = Some(json!(1));
        app.destination_id = Some(bad);
        assert_manual_watch(&app, &source);
    }
}

fn assert_manual_watch(app: &Application, source: &BTreeMap<String, Owner>) {
    let suggestion = watch_suggestion(app, source, &BTreeSet::new()).unwrap();
    assert_eq!(suggestion["status"], "manual_review");
    assert!(suggestion.get("ordered_patterns").is_none());
}

#[test]
fn even_an_unselected_duplicate_location_blocks_watch_suggestion() {
    let owner = GRAFANA_OWNERS[0];
    let saved = format!("{owner}/**");
    let (mut selected, source) = grafana_fixture(owner, Some(&saved));
    let (mut duplicate, _) = grafana_fixture(owner, Some(&saved));
    selected.uuid = "selected".into();
    duplicate.uuid = "unselected".into();
    let mut snapshot: Snapshot = serde_json::from_value(json!({"applications": []})).unwrap();
    snapshot.selected_application_ids = Some(vec![selected.uuid.clone()]);
    snapshot.applications = vec![selected, duplicate];
    assert_eq!(
        watch_suggestions(&snapshot, &source).unwrap(),
        [json!({"uuid": "selected", "status": "manual_review"})]
    );
}

fn watch_scope_fixture() -> Value {
    json!({"applications": [{
        "uuid": "fixture",
        "name": "Fixture",
        "base_directory": "/services/gateway",
        "git_repository": REPOSITORY
    }]})
}

#[test]
fn suggestions_require_explicit_scope_and_do_not_change_plain_reports() {
    let changes = Changes {
        base: "base".into(),
        head: "head".into(),
        net: Paths::new(),
        introduced: Paths::new(),
    };
    let source = BTreeMap::new();
    let mut snapshot = watch_scope_fixture();
    let baseline = audit(snapshot.clone(), &source, &changes).unwrap();
    assert!(baseline.get("watch_suggestions").is_none());
    assert!(audit_with_watch_suggestions(snapshot.clone(), &source, &changes).is_err());
    snapshot["selected_application_ids"] = json!(["unknown"]);
    assert!(audit_with_watch_suggestions(snapshot.clone(), &source, &changes).is_err());
    snapshot["selected_application_ids"] = json!(["fixture"]);
    let mut opt_in = audit_with_watch_suggestions(snapshot, &source, &changes).unwrap();
    let suggestions = opt_in.as_object_mut().unwrap().remove("watch_suggestions");
    assert_eq!(suggestions, Some(json!([])));
    assert_eq!(opt_in, baseline);
}

fn owner() -> Owner {
    Owner {
        directory: "services/hands/example".into(),
        dependencies: Paths::new(),
        watch_inputs: None,
    }
}

fn saved_application() -> Application {
    serde_json::from_value(json!({
        "uuid": "fixture", "name": "Local fixture",
        "git_repository": "https://github.com/KobaProduction/Briareus.git",
        "git_branch": "v1", "base_directory": "/services/hands/example",
        "docker_compose_location": "/docker-compose.coolify.yaml",
        "watch_paths": "services/hands/example/**",
        "environment_id": "example-environment",
        "destination_id": "example-destination"
    }))
    .unwrap()
}

#[test]
fn config_findings_keep_exact_order_for_known_and_unknown_owners() {
    let bad = serde_json::from_value(json!({
        "uuid": "fixture", "name": "Local fixture",
        "base_directory": "/services/hands/example",
        "is_auto_deploy_enabled": false
    }))
    .unwrap();
    let mut expected = [
        "wrong_branch",
        "wrong_compose_location",
        "wrong_watch_paths",
        "auto_deploy_disabled",
        "wrong_repository",
        "missing_node_identity",
    ];
    assert_eq!(config_errors(&bad, Some(&owner())), expected);
    expected[2] = "unknown_source_owner";
    assert_eq!(config_errors(&bad, None), expected);
}

#[test]
fn config_findings_accept_absent_auto_deploy_and_unchanged_owner_scope() {
    let mut app = saved_application();
    let owner = owner();
    assert!(config_errors(&app, Some(&owner)).is_empty());
    app.is_auto_deploy_enabled = Some(true);
    assert!(config_errors(&app, Some(&owner)).is_empty());
    app.destination_id = None;
    assert_eq!(config_errors(&app, Some(&owner)), ["missing_node_identity"]);
}
