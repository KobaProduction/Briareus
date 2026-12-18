use super::graph;
use serde_json::{Value, json};

fn case(feature: &str, kind: &str, name: &str) -> Value {
    let dep = json!({"name": name, "pkg": "dep", "dep_kinds":[{"kind":kind,"target":null}]});
    json!({"resolve":{"nodes":[{"id":"git","features":[feature],"deps":[dep]}]}})
}

#[test]
fn real_feature_and_dependency_changes_are_not_equivalent() {
    let base = graph(&case("a", "normal", "tokio"), "git").unwrap();
    assert_ne!(base, graph(&case("b", "normal", "tokio"), "git").unwrap());
    assert_ne!(base, graph(&case("a", "normal", "other"), "git").unwrap());
    assert_ne!(base, graph(&case("a", "dev", "tokio"), "git").unwrap());
}

#[test]
fn only_the_shared_packages_two_known_dev_edges_are_optional() {
    let tokio = case("a", "dev", "tokio");
    let rmcp = case("a", "dev", "rmcp");
    let other = case("a", "dev", "unrelated");
    assert_eq!(graph(&tokio, "git").unwrap(), graph(&rmcp, "git").unwrap());
    assert_ne!(graph(&tokio, "git").unwrap(), graph(&other, "git").unwrap());
    assert_ne!(
        graph(&tokio, "other").unwrap(),
        graph(&rmcp, "other").unwrap()
    );
}
