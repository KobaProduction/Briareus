use briareus_compose::{owner_paths, read, resolve};
use serde_json::{Value, json};
use std::path::Path;

fn declares_commit(entries: &Value) -> bool {
    match entries {
        Value::Object(mapping) => mapping.contains_key("SOURCE_COMMIT"),
        Value::Array(values) => values.iter().filter_map(Value::as_str).any(|line| {
            let key = line.split_once('=').map_or(line, |(key, _)| key);
            key.trim() == "SOURCE_COMMIT"
        }),
        _ => false,
    }
}

fn check_services(file: &Path, model: &Value) {
    for (name, service) in model["services"].as_object().unwrap() {
        for (field, entries) in [
            ("environment", &service["environment"]),
            ("build.args", &service["build"]["args"]),
        ] {
            assert!(
                !declares_commit(entries),
                "{}: {name}.{field} declares SOURCE_COMMIT. Coolify supplies it at runtime.",
                file.display()
            );
        }
    }
}

#[test]
fn coolify_owns_the_runtime_commit_for_every_service() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let sources = owner_paths(&root.join("services")).unwrap();
    assert!(!sources.is_empty());
    for source in sources {
        check_services(&source, &resolve(&root, &source).unwrap());
        let generated = source.with_file_name("docker-compose.coolify.yaml");
        check_services(&generated, &read(&generated).unwrap());
    }
}

#[test]
fn even_empty_and_pass_through_declarations_shadow_the_runtime_commit() {
    assert!(declares_commit(
        &json!({"SOURCE_COMMIT": "${SOURCE_COMMIT:-}"})
    ));
    assert!(declares_commit(&json!({"SOURCE_COMMIT": null})));
    assert!(declares_commit(&json!(["SOURCE_COMMIT="])));
    assert!(declares_commit(&json!(["SOURCE_COMMIT"])));
    assert!(!declares_commit(&json!(["OTHER_SOURCE_COMMIT=ok"])));
    assert!(!declares_commit(&json!({"OTHER": "SOURCE_COMMIT"})));
}
