use super::{INCLUDE, hashed_binary, regular_text, require_rule, same_binary};
use std::{fs, path::Path};

#[test]
fn exact_output_rule_not_a_phony_dependency_or_a_different_target() {
    let binary = Path::new("/demo/build_script_build-deadbeef");
    let target = binary.display();
    let good = format!("{target}: build.rs {INCLUDE}\n");
    assert!(require_rule(&good, binary).is_ok());
    for bad in [
        format!("{target}: build.rs\n{INCLUDE}:\n"),
        format!("{target}.d: build.rs {INCLUDE}\n"),
        format!("/other: build.rs {INCLUDE}\n"),
        format!("{target}: {INCLUDE}\n"),
        good.repeat(2),
    ] {
        assert!(require_rule(&bad, binary).is_err(), "{bad}");
    }
}

#[cfg(unix)]
#[test]
fn sibling_must_be_the_same_regular_file_and_rules_cannot_be_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let reported = dir.path().join("build-script-build");
    let sibling = dir.path().join("hashed");
    let other = dir.path().join("copy");
    fs::write(&reported, "fixture").unwrap();
    fs::hard_link(&reported, &sibling).unwrap();
    fs::copy(&reported, &other).unwrap();
    assert!(same_binary(&reported, &sibling).is_ok());
    assert!(same_binary(&reported, &other).is_err());
    let link = dir.path().join("alias");
    std::os::unix::fs::symlink(&reported, &link).unwrap();
    assert!(same_binary(&reported, &link).is_err());
    assert!(regular_text(&link).is_err());
}

#[test]
fn another_provider_and_unverified_hash_do_not_select_any_dep_info() {
    let dir = Path::new("/target/debug/build");
    let path = dir.join("briareus-github-0123456789abcdef/build-script-build");
    assert!(hashed_binary(&path, "github").is_ok());
    assert!(hashed_binary(&path, "gitlab").is_err());
    let forged = dir.join("briareus-github-custom/build-script-build");
    assert!(hashed_binary(&forged, "github").is_err());
}
