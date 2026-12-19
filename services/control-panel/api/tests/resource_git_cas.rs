//! Actual atomic Git ref compare-and-swap in a disposable bare repository.
//! No remote, credentials, Docker or access to the user's repository.
use briareus_control_panel_api::{
    WorkloadLimits,
    chromium_resource_policy::{Site, Source, patch, reviewed_shape},
};
#[path = "support/resource_git_fixture.rs"]
mod git;
use git::{AUDIT, BRANCH, Fixture, INITIAL};

fn initial_limits() -> WorkloadLimits {
    WorkloadLimits {
        cpu_millicores: 1250,
        memory_mib: 1536,
        pids_limit: 512,
        shm_mib: 128,
    }
}
fn candidate(mem: u32) -> String {
    let old = initial_limits();
    let signed = Source {
        site: Site::Tambov,
        approved_shape: reviewed_shape(INITIAL, &(&old).into()).unwrap(),
        current: (&old).into(),
    };
    patch(
        &signed,
        INITIAL,
        &WorkloadLimits {
            memory_mib: mem,
            ..old
        },
    )
    .unwrap()
}

fn race(git: &Fixture, previous: &str, left: &str, right: &str) -> (bool, bool) {
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|t| {
        let run = |candidate: &str| {
            gate.wait();
            git.cas(previous, previous, candidate)
        };
        let one = t.spawn(move || run(left));
        let two = run(right);
        (one.join().unwrap(), two)
    })
}

#[test]
fn actual_git_atomic_cas_writes_exact_recipe_and_audit_once() {
    let git = Fixture::new();
    let base = git.ref_tip(BRANCH);
    let left = git.commit(
        &candidate(2048),
        Some(&base),
        "node=tambov actor=fixture revision=2 nonce=left",
    );
    let right = git.commit(
        &candidate(4096),
        Some(&base),
        "node=tambov actor=fixture revision=3 nonce=right",
    );
    let (a, b) = race(&git, &base, &left, &right);
    assert_ne!(a, b);
    let accepted = if a { &left } else { &right };
    verify_persisted(&git, accepted, if a { 2048 } else { 4096 });
    verify_atomic_failure(&git, accepted, &base);
}

fn verify_persisted(git: &Fixture, accepted: &str, requested: u32) {
    assert_eq!(git.ref_tip(BRANCH), accepted);
    assert_eq!(git.ref_tip(AUDIT), accepted);
    let spec = format!("{BRANCH}:{}", Site::Tambov.path());
    assert_eq!(
        git.output(&["show", &spec], ""),
        candidate(requested).trim_end()
    );
}

fn verify_atomic_failure(git: &Fixture, head: &str, stale: &str) {
    let replay = git.commit(&candidate(8192), Some(head), "fixture stale audit update");
    assert!(!git.cas(head, stale, &replay));
    // A stale audit reference must leave the branch unchanged, even though its own CAS matched.
    assert_eq!(git.ref_tip(BRANCH), head);
    assert_eq!(git.ref_tip(AUDIT), head);
}
