//! CI compiles local tests too. Changes to tests within a dependency do not
//! change its consumers, except for fixtures imported into a consumer's suite.
use super::Owner;

pub fn affected(owner: &Owner, path: &str) -> bool {
    if within(path, &owner.directory).is_some() {
        return true;
    }
    owner.dependencies.iter().any(|dep| {
        let Some(relative) = within(path, dep) else {
            return false;
        };
        match relative.split('/').next() {
            Some("tests" | "test_support" | "benches" | "examples") => {
                imported_fixture(&owner.directory, path)
            }
            _ => true,
        }
    })
}

fn within<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    path.strip_prefix(dir)?.strip_prefix('/')
}

// Integration suites include selected files through #[path] and include_str!.
// They are test dependencies and must never be treated as Docker inputs.
fn imported_fixture(owner: &str, path: &str) -> bool {
    if let Some(id) = owner.strip_prefix("services/hands/svc/") {
        return path == "shared/git/tests/support/replay.rs"
            || path == format!("shared/git/tests/reference/{id}.json");
    }
    path.starts_with("shared/provider-accounts/tests/support/")
        && matches!(
            owner,
            "services/hands/infrastructure/waylane"
                | "services/hands/observability/grafana"
                | "services/hands/observability/signoz"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_harness_is_shared_but_reference_data_is_per_owner() {
        for (id, other) in [("github", "gitlab"), ("gitlab", "github")] {
            let owner = Owner {
                directory: format!("services/hands/svc/{id}"),
                dependencies: ["shared/git".into()].into(),
                watch_inputs: None,
            };
            let fixture = |name| format!("shared/git/tests/reference/{name}.json");
            assert!(affected(&owner, "shared/git/tests/support/replay.rs"));
            assert!(affected(&owner, &fixture(id)));
            assert!(!affected(&owner, &fixture(other)));
            assert!(!affected(&owner, "shared/git/tests/mcp_contract.rs"));
        }
    }

    #[test]
    fn unrelated_test_changes_cannot_hide_a_runtime_input() {
        let owner = Owner {
            directory: "services/hands/svc/gitlab".into(),
            dependencies: ["shared/provider-accounts".into()].into(),
            watch_inputs: None,
        };
        assert!(!affected(
            &owner,
            "shared/provider-accounts/tests/support/disposable.rs"
        ));
        assert!(!affected(
            &owner,
            "shared/provider-accounts-extra/src/lib.rs"
        ));
        assert!(affected(&owner, "shared/provider-accounts/src/lib.rs"));
        assert!(affected(
            &owner,
            "services/hands/svc/gitlab/tests/contracts.rs"
        ));
    }
}
