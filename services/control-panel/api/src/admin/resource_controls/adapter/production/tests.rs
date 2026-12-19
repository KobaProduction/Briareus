use super::super::{
    auth::{seal, verify},
    wire::{Envelope, Receipt, Runtime},
};
use super::*;
use axum::{Json, Router, extract::State, routing::post};
use jsonwebtoken::{DecodingKey, EncodingKey};
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;
#[path = "../../../../../tests/support/resource_git_fixture.rs"]
mod git_fixture;
mod peers;

use git_fixture::{AUDIT, BRANCH, Fixture, INITIAL};
use peers::{Broker, Observer, PeerGrant};

const NODE: &str = "isolated-tambov";

fn limits() -> super::super::super::model::Limits {
    super::super::super::model::Limits {
        cpu_millicores: 1250,
        memory_mib: 1536,
        pids_limit: 512,
        shm_mib: 128,
    }
}
fn boot_config() -> Config {
    let shape = reviewed_shape(INITIAL, &(&limits()).into()).unwrap();
    config::fixture(NODE, Site::Tambov, shape)
}
struct Harness {
    authority: Provisioned,
    git: Arc<Fixture>,
    available: Arc<AtomicBool>,
    _socket_dir: TempDir,
    tasks: Vec<tokio::task::JoinHandle<std::io::Result<()>>>,
}
impl Harness {
    fn start() -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let git = Arc::new(Fixture::new());
        let available = Arc::new(AtomicBool::new(true));
        let (tasks, authority) = fixture_ports(&dir, git.clone(), available.clone());
        Self {
            authority,
            git,
            available,
            _socket_dir: dir,
            tasks,
        }
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
struct TestKeys {
    owner: EncodingKey,
    peers: (PeerGrant, PeerGrant),
}
fn keys(dir: &TempDir) -> TestKeys {
    let (owner, verify) = pair(dir, "controller");
    let (pub_sign, pub_verify) = pair(dir, "publisher");
    let (obs_sign, obs_verify) = pair(dir, "observer");
    TestKeys {
        owner,
        peers: (
            PeerGrant {
                sign: pub_sign,
                peer: verify.clone(),
                verify: pub_verify,
            },
            PeerGrant {
                sign: obs_sign,
                peer: verify,
                verify: obs_verify,
            },
        ),
    }
}
fn pair(dir: &TempDir, label: &str) -> (EncodingKey, DecodingKey) {
    let input = dir.path().join(format!("{label}.key"));
    let output = dir.path().join(format!("{label}.pub"));
    let mut make = std::process::Command::new("openssl");
    make.args(["genpkey", "-algorithm", "ED25519", "-out"])
        .arg(&input);
    let mut extract = std::process::Command::new("openssl");
    extract
        .args(["pkey", "-in"])
        .arg(&input)
        .args(["-pubout", "-out"])
        .arg(&output);
    for cmd in [&mut make, &mut extract] {
        assert!(cmd.status().unwrap().success());
    }
    (
        EncodingKey::from_ed_pem(&std::fs::read(input).unwrap()).unwrap(),
        DecodingKey::from_ed_pem(&std::fs::read(output).unwrap()).unwrap(),
    )
}
fn change(prior: &RuntimeObservation) -> Change {
    Change {
        site: Site::Tambov,
        expected_head: prior.head.clone(),
        expected_previous_revision: None,
        expected_runtime_container: "ab".repeat(32),
        revision: 1,
        actor: "fixture-admin".into(),
        nonce: uuid::Uuid::new_v4().simple().to_string(),
        limits: super::super::super::model::Limits {
            memory_mib: 2048,
            ..limits()
        },
        contents: "arbitrary payload must never reach the publisher".into(),
    }
}

#[tokio::test]
async fn authenticated_private_peers_use_real_git_and_never_report_fake_runtime() {
    let h = Harness::start();
    let before = h.authority.observe(Site::Tambov).await.unwrap();
    assert!(before.eligible);
    let receipt = h.authority.commit(change(&before)).await.unwrap();
    assert_eq!(h.git.ref_tip(BRANCH), receipt.commit);
    assert_eq!(h.git.ref_tip(AUDIT), receipt.commit);
    assert!(h.authority.commit(change(&before)).await.is_err());
    let after = h.authority.observe(Site::Tambov).await.unwrap();
    assert!(!after.eligible);
    assert!(after.current.is_none());
    assert_eq!(after.applied.unwrap().limits.memory_mib, 2048);
}

#[tokio::test]
async fn unavailable_runtime_observer_blocks_eligibility() {
    let h = Harness::start();
    let before = h.authority.observe(Site::Tambov).await.unwrap();
    h.available.store(false, Ordering::Relaxed);
    assert!(h.authority.commit(change(&before)).await.is_err());
    let snapshot = h.authority.observe(Site::Tambov).await.unwrap();
    assert!(!snapshot.eligible);
    assert!(snapshot.current.is_none());
    assert!(h.authority.observe(Site::Morshansk).await.is_err());
    assert_eq!(h.git.ref_tip(BRANCH), h.git.ref_tip(AUDIT));
}

fn fixture_ports(
    dir: &TempDir,
    git: Arc<Fixture>,
    available: Arc<AtomicBool>,
) -> (peers::Jobs, Provisioned) {
    let authority = boot_config();
    let keys = keys(dir);
    let obs = Observer {
        head: git.ref_tip(BRANCH),
        available,
    };
    let broker = Broker {
        git,
        shape: authority.approved_shape,
    };
    let (tasks, publisher, observer) = peers::connect(dir, keys.peers, broker, obs);
    let authority = Provisioned {
        cfg: authority,
        owner_sign: Arc::new(keys.owner),
        publisher,
        observer,
    };
    (tasks, authority)
}
