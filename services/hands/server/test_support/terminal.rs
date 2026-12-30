use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
struct GitFixture {
    state: Arc<MutexFixture>,
    count: Arc<AtomicUsize>,
    url: String,
    server: tokio::task::JoinHandle<()>,
    github: ServiceIdentity,
    gitlab: ServiceIdentity,
}

impl GitFixture {
    fn catalog_provider(id: &str) -> ServiceIdentity {
        let name = if id == "github" { "GitHub" } else { "GitLab" };
        ServiceIdentity::new(id, name, "svc").unwrap()
    }

    async fn listener(
        state: &Arc<MutexFixture>,
        count: &Arc<AtomicUsize>,
        github: &ServiceIdentity,
        gitlab: &ServiceIdentity,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let app = git_fixture_router(state, count, github, gitlab);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, server)
    }

    async fn open() -> Self {
        let github = Self::catalog_provider("github");
        let gitlab = Self::catalog_provider("gitlab");
        let count = Arc::new(AtomicUsize::new(0));
        let state = Arc::new(MutexFixture::default());
        let (url, server) = Self::listener(&state, &count, &github, &gitlab).await;
        Self {
            state,
            count,
            url,
            server,
            github,
            gitlab,
        }
    }

    fn active(&self) -> BTreeSet<String> {
        BTreeSet::from(["github".into(), "gitlab".into()])
    }

    fn inventory(&self) -> Vec<ServiceIdentity> {
        vec![self.github.clone(), self.gitlab.clone()]
    }

    fn origin(&self, service: &ServiceIdentity) -> String {
        format!("{}/{}", self.url, service.id)
    }
}

fn github_fixture_route(
    state: &Arc<MutexFixture>,
    count: &Arc<AtomicUsize>,
    github: &ServiceIdentity,
) -> axum::routing::MethodRouter {
    let (state, count, github) = (state.clone(), count.clone(), github.clone());
    axum::routing::get(move || {
        let (state, count, github) = (state.clone(), count.clone(), github.clone());
        async move { github_health(state, count, github).await }
    })
}

fn gitlab_fixture_route(
    state: &Arc<MutexFixture>,
    count: &Arc<AtomicUsize>,
    gitlab: &ServiceIdentity,
) -> axum::routing::MethodRouter {
    let (state, count, gitlab) = (state.clone(), count.clone(), gitlab.clone());
    axum::routing::get(move || {
        let (state, count, gitlab) = (state.clone(), count.clone(), gitlab.clone());
        async move { gitlab_health(state, count, gitlab).await }
    })
}

fn git_fixture_router(
    state: &Arc<MutexFixture>,
    count: &Arc<AtomicUsize>,
    github: &ServiceIdentity,
    gitlab: &ServiceIdentity,
) -> axum::Router {
    axum::Router::new()
        .route(
            "/github/health/discovery",
            github_fixture_route(state, count, github),
        )
        .route(
            "/gitlab/health/discovery",
            gitlab_fixture_route(state, count, gitlab),
        )
}

async fn github_health(
    state: Arc<MutexFixture>,
    count: Arc<AtomicUsize>,
    identity: ServiceIdentity,
) -> axum::Json<Value> {
    count.fetch_add(1, Ordering::Relaxed);
    axum::Json(json!({"service":identity,"environment":"test",
        "ready":state.github.load(Ordering::Relaxed)}))
}

async fn gitlab_health(
    state: Arc<MutexFixture>,
    count: Arc<AtomicUsize>,
    identity: ServiceIdentity,
) -> axum::Json<Value> {
    count.fetch_add(1, Ordering::Relaxed);
    let environment = if state.gitlab.load(Ordering::Relaxed) {
        "test"
    } else {
        "wrong"
    };
    axum::Json(json!({"service":identity,"environment":environment,"ready":true}))
}

async fn assert_live_provider_hints(guidance: &GitGuidance, fixture: &GitFixture) {
    let original =
        json!({"exit_code":128,"stderr":"fatal: Authentication failed private-fixture-token"});
    for (github, gitlab) in [(false, false), (true, false), (false, true), (true, true)] {
        fixture.state.github.store(github, Ordering::Relaxed);
        fixture.state.gitlab.store(gitlab, Ordering::Relaxed);
        let value = guidance
            .annotate_with(original.clone(), || async {
                let active = fixture.active();
                let inventory = fixture.inventory();
                guidance
                    .provider_set(&active, &inventory, |service| fixture.origin(service))
                    .await
            })
            .await;
        assert_eq!(value["stderr"], original["stderr"]);
        assert_live_hint(&value, &original, ExpectedProviders { github, gitlab });
    }
}

struct ExpectedProviders {
    github: bool,
    gitlab: bool,
}

fn assert_live_hint(value: &Value, original: &Value, expected: ExpectedProviders) {
    if !expected.github && !expected.gitlab {
        assert_eq!(value, original);
        return;
    }
    let hint = &value["git_auth_hint"];
    assert_eq!(hint.get("github").is_some(), expected.github);
    assert_eq!(hint.get("gitlab").is_some(), expected.gitlab);
    assert!(!hint.to_string().contains("private-fixture-token"));
    if expected.github {
        assert_eq!(
            hint["github"]["required_arguments"],
            json!(["account_id", "repository", "destination"])
        );
    }
}

async fn assert_unrelated_output_unmodified(guidance: &GitGuidance, fixture: &GitFixture) {
    for value in [
        json!({"exit_code":0,"stderr":"fatal: Authentication failed"}),
        json!({"exit_code":128,"timed_out":true,"stderr":"fatal: Authentication failed"}),
        json!({"state":"running","output":"fatal: Authentication failed"}),
        json!({"exit_code":1,"stderr":"npm ERR! Authentication failed"}),
    ] {
        let annotated = guidance
            .annotate_with(value.clone(), || async {
                let active = fixture.active();
                let inventory = fixture.inventory();
                guidance
                    .provider_set(&active, &inventory, |service| fixture.origin(service))
                    .await
            })
            .await;
        assert_eq!(annotated, value);
    }
}

async fn assert_registry_error_unmodified(guidance: &GitGuidance, original: &Value) {
    assert_eq!(
        guidance
            .annotate_with(original.clone(), || async {
                anyhow::bail!("registry unavailable")
            })
            .await,
        *original
    );
}

async fn assert_no_false_git_hints(guidance: &GitGuidance, fixture: &GitFixture) {
    let original = json!({
        "exit_code":128,"stderr":"fatal: Authentication failed private-fixture-token"
    });
    let count_before = fixture.count.load(Ordering::Relaxed);
    assert_unrelated_output_unmodified(guidance, fixture).await;
    assert_eq!(fixture.count.load(Ordering::Relaxed), count_before);
    assert_inactive_provider_denials(guidance, fixture).await;
    assert_registry_error_unmodified(guidance, &original).await;
}

async fn assert_inactive_provider_denials(guidance: &GitGuidance, fixture: &GitFixture) {
    let inventory = fixture.inventory();
    let origin = |service: &ServiceIdentity| fixture.origin(service);
    assert!(
        guidance
            .provider_set(&BTreeSet::new(), &inventory, origin)
            .await
            .unwrap()
            .is_empty()
    );
    let mut bad = fixture.github.clone();
    bad.group = "unexpected".into();
    assert!(
        guidance
            .provider_set(&BTreeSet::from(["github".into()]), &[bad], origin)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn git_guidance_probes_only_live_catalog_providers_and_keeps_output() {
    let fixture = GitFixture::open().await;
    let guidance = GitGuidance::new(None, "test".into()).unwrap();
    assert_live_provider_hints(&guidance, &fixture).await;
    assert_no_false_git_hints(&guidance, &fixture).await;
    fixture.server.abort();
}
#[derive(Default)]
struct MutexFixture {
    github: std::sync::atomic::AtomicBool,
    gitlab: std::sync::atomic::AtomicBool,
}
