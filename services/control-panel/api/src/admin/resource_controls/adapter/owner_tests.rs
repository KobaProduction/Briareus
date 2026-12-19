use super::*;
use crate::admin::resource_controls::adapter::auth::{seal, verify};
use crate::admin::resource_controls::chromium_plan::reviewed_shape;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const NODE: &str = "fixture-tambov";

#[derive(Clone, Default)]
struct Fixture(Arc<Mutex<Option<Previous>>>);

fn limits() -> Limits {
    Limits {
        cpu_millicores: 1250,
        memory_mib: 1536,
        pids_limit: 512,
        shm_mib: 128,
    }
}
fn compose() -> String {
    "services:\n  provider-chromium:\n    image: chromium:fixture\n    # briareus-resource-controller: v1\n    cpus: \"1.250\"\n    mem_limit: \"1536m\"\n    pids_limit: 512\n    shm_size: \"128m\"\n    volumes:\n      - profile:/data\n".into()
}
fn sample(current: Limits) -> Observation {
    Observation {
        deploy_commit: HEAD.into(),
        container_id: "f".repeat(64),
        healthy: true,
        sampled_at: chrono::Utc::now().timestamp() as u64,
        limits: (&current).into(),
    }
}
impl ChromiumAuthority for Fixture {
    async fn observe(&self, site: Site) -> Result<RuntimeObservation, ApiError> {
        let current = limits();
        let compose = compose();
        let source = Source {
            site,
            approved_shape: reviewed_shape(&compose, &(&current).into()).unwrap(),
            current: (&current).into(),
        };
        let applied = self.0.lock().unwrap().clone();
        let head = if applied.is_some() { NEXT } else { HEAD }.into();
        Ok(RuntimeObservation {
            eligible: applied.is_none(),
            source,
            head,
            compose,
            applied,
            current: Some(sample(current)),
        })
    }
    async fn commit(&self, plan: Change) -> Result<Previous, ApiError> {
        let mut state = self.0.lock().unwrap();
        if plan.expected_head != HEAD
            || state.is_some()
            || plan.expected_previous_revision.is_some()
        {
            return Err(ApiError::conflict("stale fixture"));
        }
        assert_eq!(plan.site, Site::Tambov);
        assert!(plan.contents.contains("    mem_limit: \"2048m\"\n"));
        assert!(plan.contents.contains("      - profile:/data\n"));
        let previous = Previous {
            revision: plan.revision,
            base_head: HEAD.into(),
            commit: NEXT.into(),
            limits: plan.limits,
        };
        *state = Some(previous.clone());
        Ok(previous)
    }
}

fn keys(root: &TempDir, label: &str) -> (EncodingKey, DecodingKey) {
    let private = root.path().join(format!("{label}.key"));
    let public = root.path().join(format!("{label}.pub"));
    gen_keys(&private, &public);
    (
        EncodingKey::from_ed_pem(&std::fs::read(private).unwrap()).unwrap(),
        DecodingKey::from_ed_pem(&std::fs::read(public).unwrap()).unwrap(),
    )
}
fn gen_keys(private: &std::path::Path, public: &std::path::Path) {
    let mut make = std::process::Command::new("openssl");
    make.args(["genpkey", "-algorithm", "ED25519", "-out"])
        .arg(private);
    let mut extract = std::process::Command::new("openssl");
    extract
        .args(["pkey", "-in"])
        .arg(private)
        .args(["-pubout", "-out"])
        .arg(public);
    for cmd in [&mut make, &mut extract] {
        assert!(cmd.status().unwrap().success());
    }
}
struct Session {
    root: TempDir,
    sign: EncodingKey,
    verify: DecodingKey,
    client: reqwest::Client,
    fixture: Fixture,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}
impl Session {
    fn start() -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("control.sock");
        let (sign, read) = keys(&dir, "request");
        let (write, verify) = keys(&dir, "response");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let fixture = Fixture::default();
        let task = serve_fixture(listener, fixture.clone(), read, write);
        let client = fixture_client(socket);
        Self {
            root: dir,
            sign,
            verify,
            client,
            fixture,
            task,
        }
    }
    async fn send(&self, message: &str) -> reqwest::Response {
        self.client
            .post("http://resource-controller.invalid/v1/resources")
            .json(&message)
            .send()
            .await
            .unwrap()
    }
}
fn serve_fixture(
    listener: tokio::net::UnixListener,
    authority: Fixture,
    read: DecodingKey,
    write: EncodingKey,
) -> tokio::task::JoinHandle<std::io::Result<()>> {
    let owner = Owner {
        authority,
        site: Site::Tambov,
        node: NODE.into(),
        read,
        write,
    };
    tokio::spawn(async move { axum::serve(listener, owner_router(owner)).await })
}
impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn intent() -> Request {
    Request::Submit {
        revision: 2,
        actor: "fixture-admin".into(),
        expected_head: HEAD.into(),
        limits: Limits {
            memory_mib: 2048,
            ..limits()
        },
    }
}
fn binding(node: &str) -> Binding {
    Binding {
        node: node.into(),
        target: "provider-chromium".into(),
        nonce: uuid::Uuid::new_v4().simple().to_string(),
    }
}
fn sign(s: &Session, b: Binding) -> String {
    seal(&s.sign, PANEL, CONTROLLER, b, intent()).unwrap()
}
#[tokio::test]
async fn signed_socket_rejects_replay_and_preserves_audited_target() {
    let s = Session::start();
    let b = binding(NODE);
    let command = sign(&s, b.clone());
    let accepted = s
        .send(&command)
        .await
        .error_for_status()
        .unwrap()
        .json::<String>()
        .await
        .unwrap();
    let receipt = verify::<Receipt>(&s.verify, CONTROLLER, PANEL, &accepted).unwrap();
    assert_eq!(receipt.binding, b);
    assert_eq!(receipt.data.verify(&intent()).unwrap().commit, NEXT);
    assert!(!s.send(&command).await.status().is_success());
    assert_eq!(s.fixture.0.lock().unwrap().as_ref().unwrap().revision, 2);
}
#[tokio::test]
async fn rejects_other_node_and_forged_issuer_before_any_write() {
    let s = Session::start();
    assert_eq!(
        s.send(&sign(&s, binding("other"))).await.status(),
        reqwest::StatusCode::FORBIDDEN
    );
    let bad = seal(&s.sign, CONTROLLER, PANEL, binding(NODE), intent()).unwrap();
    assert_eq!(
        s.send(&bad).await.status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert!(s.fixture.0.lock().unwrap().is_none());
}

#[tokio::test]
async fn panel_adapter_accepts_submission_without_inventing_runtime_state() {
    let s = Session::start();
    let adapter = panel_adapter(&s);
    let target = crate::admin::resource_controls::targets::Target::ProviderChromium;
    let before = adapter.state(NODE, target).await.unwrap();
    assert!(before.eligible);
    let next = Limits {
        memory_mib: 2048,
        ..limits()
    };
    let command = container_intent(target, &before.head, &next);
    let accepted = super::super::submit(Some(&adapter), command).await.unwrap();
    let after = adapter.state(NODE, target).await.unwrap();
    assert_eq!(accepted.commit, NEXT);
    assert!(!after.eligible);
    assert_eq!(after.runtime.unwrap().deploy_commit, HEAD);
}

fn panel_adapter(s: &Session) -> super::super::Controller {
    let socket = s.root.path().join("control.sock");
    let sign = std::fs::read(s.root.path().join("request.key")).unwrap();
    let verify = std::fs::read(s.root.path().join("response.pub")).unwrap();
    super::super::Controller::at(&socket, &sign, &verify).unwrap()
}
fn container_intent<'a>(
    target: crate::admin::resource_controls::targets::Target,
    head: &'a str,
    limits: &'a Limits,
) -> super::super::ApplyIntent<'a> {
    super::super::ApplyIntent {
        node: NODE,
        target,
        revision: 1,
        actor: "fixture",
        expected_head: head,
        limits,
    }
}

fn fixture_client(socket: std::path::PathBuf) -> reqwest::Client {
    reqwest::Client::builder()
        .unix_socket(socket)
        .build()
        .unwrap()
}
