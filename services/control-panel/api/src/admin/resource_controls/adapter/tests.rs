use super::{wire::*, *};

fn fixture_limits() -> Limits {
    Limits {
        cpu_millicores: 1000,
        memory_mib: 1536,
        pids_limit: 256,
        shm_mib: 128,
    }
}
#[test]
fn rejects_stale_observation() {
    let prior = Runtime {
        deploy_commit: "b".repeat(40),
        container_id: "c".repeat(64),
        sampled_at: 1,
        limits: (&fixture_limits()).into(),
        healthy: true,
    };
    assert!(!prior.fresh());
}
#[test]
fn rejects_wrong_correlated_receipt() {
    let valid = "a".repeat(40);
    let next = "b".repeat(40);
    let limits = fixture_limits();
    let receipt = Receipt {
        revision: 2,
        base_head: valid.clone(),
        commit: next,
        limits: limits.clone(),
    };
    let request = Request::Submit {
        revision: 3,
        actor: "fixture".into(),
        expected_head: valid,
        limits,
    };
    assert!(receipt.verify(&request).is_err());
}
