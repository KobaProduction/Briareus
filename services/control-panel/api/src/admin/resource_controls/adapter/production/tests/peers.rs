use super::*;
use std::io;
use std::path::Path;

pub(super) struct PeerGrant {
    pub(super) sign: EncodingKey,
    pub(super) peer: DecodingKey,
    pub(super) verify: DecodingKey,
}
#[derive(Clone)]
pub(super) struct Broker {
    pub(super) git: Arc<Fixture>,
    pub(super) shape: [u8; 32],
}
#[derive(Clone)]
pub(super) struct Observer {
    pub(super) head: String,
    pub(super) available: Arc<AtomicBool>,
}
#[derive(Clone)]
enum Service {
    Publisher(Broker),
    Observer(Observer),
}
#[derive(Clone)]
struct Peer {
    kind: Service,
    read: DecodingKey,
    write: EncodingKey,
    issuer: &'static str,
}
pub(super) type Jobs = Vec<tokio::task::JoinHandle<io::Result<()>>>;

pub(super) fn connect(
    dir: &TempDir,
    keys: (PeerGrant, PeerGrant),
    broker: Broker,
    obs: Observer,
) -> (Jobs, Port, Port) {
    let (pjob, p) = serve(
        &dir.path().join("publish.sock"),
        keys.0,
        PUBLISHER,
        Service::Publisher(broker),
    );
    let (ojob, o) = serve(
        &dir.path().join("observe.sock"),
        keys.1,
        OBSERVER,
        Service::Observer(obs),
    );
    (vec![pjob, ojob], p, o)
}
fn serve(
    path: &Path,
    keys: PeerGrant,
    issuer: &'static str,
    kind: Service,
) -> (tokio::task::JoinHandle<io::Result<()>>, Port) {
    let client = Port::new(path, issuer, keys.verify).unwrap();
    let app = Router::new()
        .route("/v1/chromium", post(exchange))
        .with_state(Peer {
            kind,
            read: keys.peer,
            write: keys.sign,
            issuer,
        });
    let listener = tokio::net::UnixListener::bind(path).unwrap();
    let worker = tokio::spawn(async move { axum::serve(listener, app).await });
    (worker, client)
}

async fn exchange(
    State(p): State<Peer>,
    Json(body): Json<String>,
) -> Result<Json<String>, ApiError> {
    let request = verify::<Query>(&p.read, OWNER, p.issuer, &body)?;
    let expected = Scope::for_site(Site::Tambov);
    authorize(&request, &expected)?;
    let response = match (&p.kind, request.data) {
        (Service::Publisher(w), Query::Source { scope }) => w.source(scope)?,
        (
            Service::Publisher(w),
            Query::CompareWrite {
                scope,
                guard,
                desired,
            },
        ) => w.cas(scope, &guard, &desired)?,
        (Service::Observer(o), Query::Observe { scope, head }) => o.observe(scope, head)?,
        _ => return Err(ApiError::unavailable()),
    };
    seal(&p.write, p.issuer, OWNER, request.binding, response).map(Json)
}
fn authorize(request: &Envelope<Query>, expected: &Scope) -> Result<(), ApiError> {
    let scope = match &request.data {
        Query::Source { scope }
        | Query::Observe { scope, .. }
        | Query::CompareWrite { scope, .. } => scope,
    };
    if request.binding.node != NODE
        || request.binding.target != "provider-chromium"
        || scope != expected
    {
        return Err(ApiError::unavailable());
    }
    Ok(())
}
fn to_value(v: impl serde::Serialize) -> Result<serde_json::Value, ApiError> {
    serde_json::to_value(v).map_err(|_| ApiError::unavailable())
}
impl Broker {
    fn source(&self, scope: Scope) -> Result<serde_json::Value, ApiError> {
        let head = self.git.ref_tip(BRANCH);
        let receipt = self.receipt();
        let current = receipt
            .as_ref()
            .map_or_else(|| (&limits()).into(), |r| (&r.limits).into());
        let spec = format!("{BRANCH}:{}", scope.path);
        let compose = format!("{}\n", self.git.output(&["show", &spec], ""));
        to_value(PublisherView {
            scope,
            head: head.clone(),
            source_deploy_commit: head,
            compose,
            current,
            receipt,
            exclusive_path: true,
            auto_deploy: true,
            rollout_admitted: true,
        })
    }
    fn receipt(&self) -> Option<Receipt> {
        let head = self.git.ref_tip(AUDIT);
        let message = self.git.output(&["show", "-s", "--format=%B", &head], "");
        let (base, desired): (String, Desired) = serde_json::from_str(&message).ok()?;
        Some(Receipt {
            revision: desired.revision,
            base_head: base,
            commit: head,
            limits: desired.limits,
        })
    }
    fn render(
        &self,
        scope: &Scope,
        expected_head: &str,
        limits_next: &super::super::super::super::model::Limits,
    ) -> Result<String, ApiError> {
        let spec = format!("{}:{}", expected_head, scope.path);
        let old = format!("{}\n", self.git.output(&["show", &spec], ""));
        let approved = Source {
            site: Site::Tambov,
            approved_shape: self.shape,
            current: (&limits()).into(),
        };
        super::super::super::super::chromium_plan::patch(&approved, &old, limits_next)
            .map_err(|_| ApiError::conflict("fixture recipe conflict"))
    }
    fn cas(
        &self,
        scope: Scope,
        guard: &Guard,
        desired: &Desired,
    ) -> Result<serde_json::Value, ApiError> {
        check_guard(self, guard)?;
        let body = self.render(&scope, &guard.expected_head, &desired.limits)?;
        let audit = self.git.ref_tip(AUDIT);
        let note = serde_json::to_string(&(&guard.expected_head, desired)).unwrap();
        let commit = self.git.commit(&body, Some(&guard.expected_head), &note);
        if !self.git.cas(&guard.expected_head, &audit, &commit) {
            return Err(ApiError::conflict("fixture CAS conflict"));
        }
        let receipt = self.receipt().unwrap();
        to_value(Written { scope, receipt })
    }
}
fn check_guard(broker: &Broker, guard: &Guard) -> Result<(), ApiError> {
    if guard.expected_head != broker.git.ref_tip(BRANCH)
        || guard.expected_previous_revision.is_some()
        || guard.expected_runtime_container != "ab".repeat(32)
    {
        return Err(ApiError::conflict("fixture deployment fence stale"));
    }
    Ok(())
}
impl Observer {
    fn observe(&self, scope: Scope, head: String) -> Result<serde_json::Value, ApiError> {
        if !self.available.load(Ordering::Relaxed) {
            return Err(ApiError::unavailable());
        }
        let observation = Runtime {
            deploy_commit: self.head.clone(),
            container_id: "ab".repeat(32),
            sampled_at: chrono::Utc::now().timestamp() as u64,
            healthy: true,
            limits: (&limits()).into(),
        };
        to_value(ObserverView {
            scope,
            requested_git_head: head,
            observation,
        })
    }
}
