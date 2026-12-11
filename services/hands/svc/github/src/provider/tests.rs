use super::*;
use axum::{
    Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use briareus_git::domain::ForkInput;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn actual_installation_type_is_authoritative_and_owner_is_exact() {
    let fixture = json!({"id":99,"repository_selection":"all",
        "account":{"login":"team","type":"Organization"}});
    let installation = decode::<Installation>(fixture.clone())
        .unwrap()
        .validate("TEAM", true)
        .unwrap();
    assert!(installation.account.kind == OwnerKind::Organization);
    assert_installation_rejected(fixture.clone(), "another");
    let mut selected = fixture;
    selected["repository_selection"] = json!("selected");
    assert_installation_rejected(selected, "team");
}

struct CapabilityDirectory(ResolvedAccount);
impl AccountDirectory for CapabilityDirectory {
    fn provider(&self) -> &str {
        "github"
    }
    async fn sources(&self) -> Result<Value, HandError> {
        Ok(json!({"sources":[]}))
    }
    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        assert_eq!(selector, "fixture");
        Ok(self.0.clone())
    }
}

fn capability_directory() -> CapabilityDirectory {
    use rsa::{
        RsaPrivateKey,
        pkcs8::{EncodePrivateKey, LineEnding},
    };
    let pem = RsaPrivateKey::new(&mut rand::thread_rng(), 2048)
        .unwrap()
        .to_pkcs8_pem(LineEnding::LF)
        .unwrap();
    CapabilityDirectory(
        serde_json::from_value(json!({
            "id":"fixture", "alias":"fixture", "provider":"github", "auth_type":"github_app",
            "external_id":"123", "base_url":"https://api.github.com", "credential":pem.as_str()
        }))
        .unwrap(),
    )
}

fn capability_installations_router() -> Router {
    Router::new()
            .route("/app", get(|| async { Json(json!({"slug":"fixture","permissions":{"repository_creation":"write","administration":"write"}})) }))
            .route("/repos/team/one/installation", get(|| async { Json(json!({"id":42})) }))
            .route("/repos/team/two/installation", get(|| async { Json(json!({"id":43})) }))
            .route("/repos/team/three/installation", get(|| async { Json(json!({"id":44})) }))
            .route("/app/installations/42/access_tokens", post(|| async { Json(json!({"token":"fixture-install-token-one","expires_at":"2030-01-01T00:00:00Z","permissions":{"contents":"write","repository_creation":"read","unrelated":"secret-marker"}})) }))
            .route("/app/installations/43/access_tokens", post(|| async { Json(json!({"token":"fixture-install-token-two","expires_at":"2030-01-01T00:00:00Z","permissions":{"contents":"read","repository_creation":"write","administration":"unexpected-sensitive-value"}})) }))
            .route("/app/installations/44/access_tokens", post(|| async { Json(json!({"token":"fixture-install-token-three","expires_at":"2030-01-01T00:00:00Z","permissions":{"contents":"write","administration":"write"}})) }))
}

fn private_repository_router() -> Router {
    Router::new().route(
        "/repos/team/{name}",
        get(|headers: HeaderMap| async move {
            assert!(
                headers["authorization"]
                    .to_str()
                    .unwrap()
                    .starts_with("Bearer fixture-install-token-")
            );
            Json(json!({"private":true,"default_branch":"main"}))
        }),
    )
}

fn public_metadata_router() -> Router {
    Router::new()
        .route(
            "/repos/public/repo",
            get(|headers: HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                Json(json!({"private":false,"default_branch":"main"}))
            }),
        )
        .route(
            "/repos/public/repo/branches",
            get(|headers: HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                Json(json!([{"name":"main","protected":false,"commit":{"sha":"abc"}}]))
            }),
        )
}

fn public_tool_router() -> Router {
    Router::new()
        .route(
            "/repos/public/repo/issues",
            get(|| async { Json(json!([])) }),
        )
        .route(
            "/repos/public/repo/pulls",
            get(|| async { Json(json!([])) }),
        )
        .route(
            "/repos/public/repo/actions/runs",
            get(|| async { Json(json!({"workflow_runs":[]})) }),
        )
}

fn bot_identity_router() -> Router {
    Router::new().route(
        "/users/{login}",
        get(
            |axum::extract::Path(login): axum::extract::Path<String>| async move {
                assert_eq!(login, "fixture[bot]");
                Json(json!({"id":123,"type":"Bot"}))
            },
        ),
    )
}

fn capability_repositories_router() -> Router {
    private_repository_router()
        .merge(public_metadata_router())
        .merge(public_tool_router())
        .merge(bot_identity_router())
}

fn capabilities_router() -> Router {
    capability_installations_router().merge(capability_repositories_router())
}

async fn serve_provider(router: Router) -> (GitHub, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let provider = GitHub {
        origin,
        ..GitHub::default()
    };
    (provider, server)
}

fn assert_installation_rights(result: &Value, creation: &str, admin: &str, contents: &str) {
    assert_eq!(
        result["provider_permissions"]["repository_creation"],
        "write"
    );
    assert_eq!(result["provider_permissions"]["administration"], "write");
    let rights = &result["repository"]["permissions"];
    assert_eq!(rights["repository_creation"], creation);
    assert_eq!(rights["administration"], admin);
    assert_eq!(rights["contents"], contents);
    let response = result.to_string();
    for secret in [
        "fixture-install-token",
        "secret-marker",
        "unexpected-sensitive-value",
    ] {
        assert!(!response.contains(secret));
    }
}

fn assert_public_capabilities(result: &Value) {
    assert_eq!(
        result["provider_permissions"]["repository_creation"],
        "write"
    );
    assert_eq!(result["repository"]["access_mode"], "public_read_fallback");
    let rights = &result["repository"]["permissions"];
    assert!(rights.get("repository_creation").is_none());
    assert!(rights.get("administration").is_none());
}

fn public_fallback_args() -> Value {
    json!({"account_id":"fixture","repository":"public/repo"})
}

async fn fallback_collaboration(provider: &GitHub, directory: &CapabilityDirectory) -> Value {
    provider
        .collaborate(
            directory,
            Collaboration::parse(Provider::GitHub, "list_issues", public_fallback_args()).unwrap(),
        )
        .await
        .unwrap()
}

async fn fallback_review(provider: &GitHub, directory: &CapabilityDirectory) -> Value {
    provider
        .review(
            directory,
            ReviewOperation::parse(
                Provider::GitHub,
                "list_pull_requests",
                public_fallback_args(),
            )
            .unwrap(),
        )
        .await
        .unwrap()
}

async fn fallback_ci(provider: &GitHub, directory: &CapabilityDirectory) -> Value {
    provider
        .ci(
            directory,
            CiOperation::parse(Provider::GitHub, "workflow_runs", public_fallback_args()).unwrap(),
        )
        .await
        .unwrap()
}

async fn verify_app_installations(provider: &GitHub, directory: &CapabilityDirectory) {
    for (repo, creation, administration, contents) in [
        ("team/one", "read", "unknown", "write"),
        ("team/two", "write", "unknown", "read"),
        ("team/three", "unknown", "write", "write"),
    ] {
        let operation = AccountOperation::parse(
            Provider::GitHub,
            "account_capabilities",
            json!({"account_id":"fixture","repository":repo}),
        )
        .unwrap();
        let result = provider.account(directory, operation).await.unwrap();
        assert_installation_rights(&result, creation, administration, contents);
    }
}

async fn verify_public_capabilities(provider: &GitHub, directory: &CapabilityDirectory) {
    let fallback = AccountOperation::parse(
        Provider::GitHub,
        "account_capabilities",
        public_fallback_args(),
    )
    .unwrap();
    let result = provider.account(directory, fallback).await.unwrap();
    assert_public_capabilities(&result);
}

async fn verify_public_branch_fallback(provider: &GitHub, directory: &CapabilityDirectory) {
    let args = json!({"account_id":"fixture","repository":"public/repo"});
    let read = provider
        .read(
            directory,
            ReadOperation::parse(Provider::GitHub, "list_branches", args.clone()).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(read["access_mode"], "public_read_fallback");
    assert_eq!(read["branches"][0]["mutation_allowed"], false);
}

async fn verify_cross_domain_fallback(provider: &GitHub, directory: &CapabilityDirectory) {
    for result in [
        fallback_collaboration(provider, directory).await,
        fallback_review(provider, directory).await,
        fallback_ci(provider, directory).await,
    ] {
        assert_eq!(result["access_mode"], "public_read_fallback");
    }
}

#[tokio::test]
async fn capabilities_distinguish_app_ceiling_from_installation_permissions() {
    let directory = capability_directory();
    let (provider, server) = serve_provider(capabilities_router()).await;
    verify_app_installations(&provider, &directory).await;
    verify_public_capabilities(&provider, &directory).await;
    verify_public_branch_fallback(&provider, &directory).await;
    verify_cross_domain_fallback(&provider, &directory).await;
    server.abort();
}

type CapturedRequests = Arc<Mutex<Vec<Value>>>;

fn user_identity_router() -> Router {
    Router::new()
        .route(
            "/user",
            get(|| async { Json(json!({"login":"me","type":"User"})) }),
        )
        .route(
            "/users/team",
            get(|| async { Json(json!({"login":"team","type":"Organization"})) }),
        )
        .route(
            "/users/other-person",
            get(|| async { Json(json!({"login":"other-person","type":"User"})) }),
        )
}

fn personal_repo_router(created: CapturedRequests) -> Router {
    Router::new().route(
        "/user/repos",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let created = created.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer synthetic-token");
                created.lock().unwrap().push(body);
                (
                    StatusCode::CREATED,
                    Json(json!({"id":8,"name":"repo","full_name":"me/repo",
                "owner":{"login":"me"},"private":true,"default_branch":"main"})),
                )
            }
        }),
    )
}

fn organization_repo_router(created: CapturedRequests) -> Router {
    Router::new().route(
        "/orgs/team/repos",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let created = created.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer synthetic-token");
                let name = body["name"].as_str().unwrap().to_owned();
                let private = body["private"].as_bool().unwrap();
                created.lock().unwrap().push(body);
                (
                    StatusCode::CREATED,
                    Json(organization_created_repo(&name, private)),
                )
            }
        }),
    )
}

fn user_fork_router(requests: CapturedRequests) -> Router {
    Router::new().route(
        "/repos/upstream/repo/forks",
        post(move |Json(body): Json<Value>| {
            let requests = requests.clone();
            async move {
                requests.lock().unwrap().push(body);
                (
                    StatusCode::ACCEPTED,
                    Json(json!({"id":7,"full_name":"team/copy",
                "html_url":"https://github.com/team/copy","private":false,"fork":true})),
                )
            }
        }),
    )
}

fn user_token_router(forks: CapturedRequests, creates: CapturedRequests) -> Router {
    user_identity_router()
        .merge(personal_repo_router(creates.clone()))
        .merge(organization_repo_router(creates))
        .merge(user_fork_router(forks))
}

fn user_token_account() -> ResolvedAccount {
    serde_json::from_value(json!({"id":"fixture","alias":"fixture",
        "provider":"github","auth_type":"github_token","base_url":"https://api.github.com",
        "credential":"synthetic-token","enabled":true,"verify_tls":true}))
    .unwrap()
}

fn user_fork_target() -> ForkTarget {
    ForkTarget::parse(
        Provider::GitHub,
        &ForkInput {
            account_id: "fixture".into(),
            repository: "upstream/repo".into(),
            namespace: "team".into(),
            name: "copy".into(),
        },
    )
    .unwrap()
}

async fn verify_user_fork(provider: &GitHub, account: &ResolvedAccount, seen: &CapturedRequests) {
    let result = provider
        .fork(account.clone(), user_fork_target())
        .await
        .unwrap();
    let value = serde_json::to_value(result).unwrap();
    assert_eq!(value["repository"], "team/copy");
    assert_eq!(value["accepted"], true);
    assert_eq!(value["ready"], false);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![json!({
            "name":"copy","default_branch_only":false,"organization":"team"
        })]
    );
}

async fn verify_personal_creation(provider: &GitHub, account: &ResolvedAccount) {
    let command = CreateOperation::parse(
        Provider::GitHub,
        json!({
            "account_id":"fixture","owner":"me","name":"repo"
        }),
    )
    .unwrap();
    let result = provider.create(account.clone(), command).await.unwrap();
    assert_eq!(
        result,
        json!({"created":true,"account_id":"fixture","full_name":"me/repo",
        "url":null,"private":true,"default_branch":"main","id":8})
    );
}

async fn verify_organization_creation(provider: &GitHub, account: &ResolvedAccount) {
    let command = CreateOperation::parse(
        Provider::GitHub,
        json!({
            "account_id":"fixture","owner":"team","name":"copy","private":false,
            "auto_init":true,"description":"fixture"
        }),
    )
    .unwrap();
    let result = provider.create(account.clone(), command).await.unwrap();
    assert_eq!(result["full_name"], "team/copy");
    assert_eq!(result["private"], false);
}

async fn verify_personal_denial(provider: &GitHub, account: &ResolvedAccount) {
    let command = CreateOperation::parse(
        Provider::GitHub,
        json!({
            "account_id":"fixture","owner":"other-person","name":"repo"
        }),
    )
    .unwrap();
    let error = provider
        .create(account.clone(), command)
        .await
        .expect_err("different personal owner must fail");
    assert!(
        error
            .to_string()
            .contains("github.provision.destination_owner")
    );
}

async fn verify_wrong_owner(provider: &GitHub, account: &ResolvedAccount) {
    let command = CreateOperation::parse(
        Provider::GitHub,
        json!({
            "account_id":"fixture","owner":"team","name":"wrong-owner"
        }),
    )
    .unwrap();
    assert!(matches!(
        provider.create(account.clone(), command).await,
        Err(HandError::InvalidResponse)
    ));
}

fn assert_creation_payloads(created: &CapturedRequests) {
    assert_eq!(
        *created.lock().unwrap(),
        vec![
            json!({"name":"repo","private":true,"description":"","auto_init":false}),
            json!({"name":"copy","private":false,"description":"fixture","auto_init":true}),
            json!({"name":"wrong-owner","private":true,"description":"","auto_init":false})
        ]
    );
}

#[tokio::test]
async fn user_token_fork_uses_real_bounded_http_and_exact_destination() {
    let seen: CapturedRequests = Arc::new(Mutex::new(Vec::new()));
    let creates: CapturedRequests = Arc::new(Mutex::new(Vec::new()));
    let (provider, server) = serve_provider(user_token_router(seen.clone(), creates.clone())).await;
    let account = user_token_account();
    verify_user_fork(&provider, &account, &seen).await;
    verify_personal_creation(&provider, &account).await;
    verify_organization_creation(&provider, &account).await;
    verify_personal_denial(&provider, &account).await;
    verify_wrong_owner(&provider, &account).await;
    assert_creation_payloads(&creates);
    server.abort();
}

fn jwt_verification_key(key: &rsa::RsaPrivateKey) -> Arc<jsonwebtoken::DecodingKey> {
    use rsa::{
        RsaPublicKey,
        pkcs8::{EncodePublicKey, LineEnding},
    };
    let pem = RsaPublicKey::from(key)
        .to_public_key_pem(LineEnding::LF)
        .unwrap();
    Arc::new(jsonwebtoken::DecodingKey::from_rsa_pem(pem.as_bytes()).unwrap())
}

fn assert_fixture_jwt(headers: &HeaderMap, key: &jsonwebtoken::DecodingKey) {
    let bearer = headers["authorization"]
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    let mut validation = jsonwebtoken::Validation::new(Algorithm::RS256);
    validation.set_issuer(&["123"]);
    let claims = jsonwebtoken::decode::<Value>(bearer, key, &validation)
        .unwrap()
        .claims;
    assert_eq!(claims["iss"], "123");
    assert!(claims["exp"].as_u64().unwrap() > claims["iat"].as_u64().unwrap());
}

fn organization_created_repo(name: &str, private: bool) -> Value {
    json!({"id":9,"name":name,"full_name":format!("team/{name}"),
        "owner":{"login":if name=="wrong-owner"{"other"}else{"team"}},
        "private":private,"default_branch":"main"})
}

fn app_source_installation_router(key: Arc<jsonwebtoken::DecodingKey>) -> Router {
    Router::new().route(
        "/repos/upstream/repo/installation",
        get(move |headers: HeaderMap| {
            assert_fixture_jwt(&headers, &key);
            async {
                Json(json!({"id":42,"repository_selection":"selected",
            "account":{"login":"upstream","type":"User"}}))
            }
        }),
    )
}

fn app_team_installation_router(key: Arc<jsonwebtoken::DecodingKey>) -> Router {
    Router::new().route(
        "/users/team/installation",
        get(move |headers: HeaderMap| {
            assert_fixture_jwt(&headers, &key);
            async {
                Json(json!({"id":99,"repository_selection":"all",
            "account":{"login":"team","type":"Organization"}}))
            }
        }),
    )
}

fn app_other_installation_router(key: Arc<jsonwebtoken::DecodingKey>) -> Router {
    Router::new().route(
        "/users/other-team/installation",
        get(move |headers: HeaderMap| {
            assert_fixture_jwt(&headers, &key);
            async {
                Json(json!({"id":100,"repository_selection":"selected",
            "account":{"login":"other-team","type":"Organization"}}))
            }
        }),
    )
}

fn app_other_token_router(key: Arc<jsonwebtoken::DecodingKey>) -> Router {
    Router::new().route(
        "/app/installations/100/access_tokens",
        post(move |headers: HeaderMap| {
            assert_fixture_jwt(&headers, &key);
            async {
                (
                    StatusCode::CREATED,
                    Json(json!({
                        "token":"destination-token","expires_at":"2030-01-01T00:00:00Z"
                    })),
                )
            }
        }),
    )
}

fn forbidden_fork_reply() -> (StatusCode, [(&'static str, &'static str); 4], Json<Value>) {
    (
        StatusCode::FORBIDDEN,
        [
            ("x-github-request-id", "TEST:123"),
            ("x-ratelimit-remaining", "6947"),
            ("x-ratelimit-resource", "core"),
            ("x-ratelimit-reset", "1796500000"),
        ],
        Json(json!({"message":"Resource not accessible by integration",
            "details":"DO-NOT-EXPOSE"})),
    )
}

fn assert_installation_rejected(value: Value, owner: &str) {
    assert!(
        decode::<Installation>(value)
            .unwrap()
            .validate(owner, true)
            .is_err()
    );
}

fn app_source_router(key: Arc<jsonwebtoken::DecodingKey>) -> Router {
    app_source_installation_router(key.clone()).merge(app_team_installation_router(key))
}

fn app_source_token_router(key: Arc<jsonwebtoken::DecodingKey>) -> Router {
    Router::new().route(
        "/app/installations/42/access_tokens",
        post(move |headers: HeaderMap| {
            assert_fixture_jwt(&headers, &key);
            async {
                (
                    StatusCode::CREATED,
                    Json(json!({
                        "token":"synthetic-installation","expires_at":"2030-01-01T00:00:00Z"
                    })),
                )
            }
        }),
    )
}

fn app_destination_router(key: Arc<jsonwebtoken::DecodingKey>) -> Router {
    app_other_installation_router(key.clone()).merge(app_other_token_router(key))
}

fn app_creation_router() -> Router {
    Router::new().route(
        "/orgs/other-team/repos",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer destination-token");
            assert_eq!(
                body,
                json!({"name":"new","private":true,
                "description":"","auto_init":false})
            );
            (
                StatusCode::CREATED,
                Json(json!({"id":12,"name":"new",
                "full_name":"other-team/new","owner":{"login":"other-team"},
                "private":true,"default_branch":"main"})),
            )
        }),
    )
}

fn app_fork_denial_router(seen: CapturedRequests) -> Router {
    Router::new().route(
        "/repos/upstream/repo/forks",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let seen = seen.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer synthetic-installation");
                assert_eq!(headers["x-github-api-version"], API_VERSION);
                seen.lock().unwrap().push(body);
                forbidden_fork_reply()
            }
        }),
    )
}

fn app_fork_router(key: Arc<jsonwebtoken::DecodingKey>, seen: CapturedRequests) -> Router {
    app_source_router(key.clone())
        .merge(app_source_token_router(key.clone()))
        .merge(app_destination_router(key))
        .merge(app_creation_router())
        .merge(app_fork_denial_router(seen))
}

fn app_test_account(pem: &str) -> ResolvedAccount {
    serde_json::from_value(json!({"id":"fixture","alias":"fixture",
        "provider":"github","auth_type":"github_app","base_url":"https://api.github.com",
        "external_id":"123","credential":pem,"enabled":true,"verify_tls":true}))
    .unwrap()
}

fn app_fork_target(repository: &str, namespace: &str) -> ForkTarget {
    ForkTarget::parse(
        Provider::GitHub,
        &ForkInput {
            account_id: "fixture".into(),
            repository: repository.into(),
            namespace: namespace.into(),
            name: "copy".into(),
        },
    )
    .unwrap()
}

async fn app_fork_error(
    provider: &GitHub,
    account: &ResolvedAccount,
    repository: &str,
    namespace: &str,
) -> String {
    provider
        .fork(account.clone(), app_fork_target(repository, namespace))
        .await
        .map(|_| ())
        .expect_err("expected provider rejection")
        .to_string()
}

async fn verify_app_fork_denial(provider: &GitHub, account: &ResolvedAccount) {
    let error = app_fork_error(provider, account, "upstream/repo", "team").await;
    for marker in [
        "github.fork.submit",
        "HTTP 403",
        "TEST:123",
        "remaining=6947",
        "integration_access_denied",
    ] {
        assert!(error.contains(marker), "{error}");
    }
    assert!(!error.contains("DO-NOT-EXPOSE"), "{error}");
}

async fn verify_missing_app_source(provider: &GitHub, account: &ResolvedAccount) {
    let error = app_fork_error(provider, account, "upstream/not-installed", "team").await;
    for marker in ["github.fork.source_installation", "HTTP 404", "public read"] {
        assert!(error.contains(marker), "{error}");
    }
}

async fn verify_selected_destination_denial(provider: &GitHub, account: &ResolvedAccount) {
    let error = app_fork_error(provider, account, "upstream/repo", "other-team").await;
    assert!(
        error.contains("github.fork.destination_installation"),
        "{error}"
    );
    assert!(error.contains("all repositories"), "{error}");
}

async fn verify_app_create(provider: &GitHub, account: &ResolvedAccount) {
    let command = CreateOperation::parse(
        Provider::GitHub,
        json!({
            "account_id":"fixture","owner":"other-team","name":"new"
        }),
    )
    .unwrap();
    let result = provider.create(account.clone(), command).await.unwrap();
    assert_eq!(result["full_name"], "other-team/new");
}

fn verify_fork_request_count(seen: &CapturedRequests) {
    assert_eq!(
        *seen.lock().unwrap(),
        vec![json!({
            "name":"copy","default_branch_only":false,"organization":"team"
        })]
    );
}

#[tokio::test]
async fn app_fork_signs_jwt_and_does_not_replay_provider_denial() {
    use rsa::{
        RsaPrivateKey,
        pkcs8::{EncodePrivateKey, LineEnding},
    };
    let key = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
    let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
    let verification = jwt_verification_key(&key);
    let seen: CapturedRequests = Arc::new(Mutex::new(Vec::new()));
    let (provider, server) = serve_provider(app_fork_router(verification, seen.clone())).await;
    let account = app_test_account(pem.as_str());
    verify_app_fork_denial(&provider, &account).await;
    verify_missing_app_source(&provider, &account).await;
    verify_selected_destination_denial(&provider, &account).await;
    verify_app_create(&provider, &account).await;
    verify_fork_request_count(&seen);
    server.abort();
}

fn installation_token_router(calls: Arc<AtomicUsize>) -> Router {
    Router::new().route(
        "/app/installations/42/access_tokens",
        post(move || {
            let calls = calls.clone();
            async move {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Json(json!({"token":format!("synthetic-installation-{n}"),
                "expires_at":"2030-01-01T00:00:00Z",
                "permissions":{"contents":"write"}}))
            }
        }),
    )
}

fn cache_account() -> ResolvedAccount {
    serde_json::from_value(json!({"id":"fixture","alias":"fixture",
        "provider":"github","auth_type":"github_app","base_url":"https://api.github.com",
        "external_id":"123","credential":"synthetic-key","enabled":true,
        "updated_at":"revision-1","verify_tls":true}))
    .unwrap()
}

async fn verify_reused_token(
    provider: &GitHub,
    account: &ResolvedAccount,
    jwt: &JsonHttp,
    count: &AtomicUsize,
) -> String {
    let first = provider
        .installation_token(account, jwt, 42, false)
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        provider.installation_token(account, jwt, 42, false),
        provider.installation_token(account, jwt, 42, false),
    );
    assert_eq!(a.unwrap().token, first.token);
    assert_eq!(b.unwrap().token, first.token);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    first.token
}

async fn verify_forced_refresh(
    provider: &GitHub,
    account: &ResolvedAccount,
    jwt: &JsonHttp,
    count: &AtomicUsize,
    first: &str,
) -> String {
    let refreshed = provider
        .installation_token(account, jwt, 42, true)
        .await
        .unwrap()
        .token;
    assert_ne!(refreshed, first);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    refreshed
}

async fn verify_revision_refresh(
    provider: &GitHub,
    account: &mut ResolvedAccount,
    jwt: &JsonHttp,
    count: &AtomicUsize,
    refreshed: &str,
) {
    account.updated_at = "revision-2".into();
    let changed = provider
        .installation_token(account, jwt, 42, false)
        .await
        .unwrap();
    assert_ne!(changed.token, refreshed);
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

async fn verify_credential_scoping(
    provider: &GitHub,
    account: &mut ResolvedAccount,
    jwt: &JsonHttp,
    count: &AtomicUsize,
) {
    account.external_id = Some("124".into());
    provider
        .installation_token(account, jwt, 42, false)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 4);
    account.credential = "rotated-synthetic-key".into();
    provider
        .installation_token(account, jwt, 42, false)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 5);
}

async fn verify_expired_token_refresh(
    provider: &GitHub,
    account: &ResolvedAccount,
    jwt: &JsonHttp,
    count: &AtomicUsize,
) {
    {
        let mut cache = provider.installation_tokens.lock().await;
        assert_eq!(cache.len(), 1);
        cache[0].expires_at = time::OffsetDateTime::now_utc() + time::Duration::seconds(15);
    }
    provider
        .installation_token(account, jwt, 42, false)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 6);
}

async fn verify_disabled_account_rejection(
    provider: &GitHub,
    account: &mut ResolvedAccount,
    jwt: &JsonHttp,
    count: &AtomicUsize,
) {
    account.enabled = false;
    assert!(matches!(
        provider.installation_token(account, jwt, 42, false).await,
        Err(HandError::AccountUnavailable)
    ));
    assert_eq!(count.load(Ordering::SeqCst), 6);
}

#[tokio::test]
async fn installation_token_cache_reuses_only_current_unexpired_authority() {
    let count = Arc::new(AtomicUsize::new(0));
    let (provider, server) = serve_provider(installation_token_router(count.clone())).await;
    let jwt = provider.client("synthetic-jwt").unwrap();
    let mut account = cache_account();
    let first = verify_reused_token(&provider, &account, &jwt, &count).await;
    let refreshed = verify_forced_refresh(&provider, &account, &jwt, &count, &first).await;
    verify_revision_refresh(&provider, &mut account, &jwt, &count, &refreshed).await;
    verify_credential_scoping(&provider, &mut account, &jwt, &count).await;
    verify_expired_token_refresh(&provider, &account, &jwt, &count).await;
    verify_disabled_account_rejection(&provider, &mut account, &jwt, &count).await;
    server.abort();
}

const CREATION_REJECTIONS: [(&str, StatusCode, &str, &str); 5] = [
    (
        "denied",
        StatusCode::FORBIDDEN,
        "6947",
        "Resource not accessible by integration",
    ),
    ("primary", StatusCode::FORBIDDEN, "0", "Rate limit exceeded"),
    (
        "secondary",
        StatusCode::FORBIDDEN,
        "6947",
        "You have exceeded a secondary rate limit",
    ),
    ("missing", StatusCode::NOT_FOUND, "6947", "Not Found"),
    (
        "conflict",
        StatusCode::UNPROCESSABLE_ENTITY,
        "6947",
        "Validation Failed",
    ),
];

fn denied_creation_classification(name: &str) -> (StatusCode, &'static str, &'static str) {
    CREATION_REJECTIONS
        .iter()
        .find(|(kind, _, _, _)| *kind == name)
        .map(|(_, status, limit, message)| (*status, *limit, *message))
        .unwrap_or((StatusCode::BAD_GATEWAY, "6947", "Uncertain outcome"))
}

fn denied_creation_reply(
    name: &str,
) -> (StatusCode, [(&'static str, &'static str); 4], Json<Value>) {
    let (status, remaining, message) = denied_creation_classification(name);
    (
        status,
        [
            ("x-github-request-id", "FIXTURE:CREATE"),
            ("x-ratelimit-remaining", remaining),
            ("x-ratelimit-reset", "1796500000"),
            ("retry-after", "15"),
        ],
        Json(json!({"message":message,"details":"fixture-sensitive-body"})),
    )
}

fn denied_creation_router(submissions: CapturedRequests) -> Router {
    Router::new()
        .route(
            "/user",
            get(|| async { Json(json!({"login":"me","type":"User"})) }),
        )
        .route(
            "/user/repos",
            post(move |Json(body): Json<Value>| {
                let submissions = submissions.clone();
                async move {
                    let name = body["name"].as_str().unwrap().to_owned();
                    submissions.lock().unwrap().push(json!(name.clone()));
                    denied_creation_reply(&name)
                }
            }),
        )
}

fn denied_creation_account() -> ResolvedAccount {
    serde_json::from_value(json!({"id":"fixture","alias":"fixture",
        "provider":"github","auth_type":"github_token","base_url":"https://api.github.com",
        "credential":"fixture-secret-token","enabled":true,"verify_tls":true}))
    .unwrap()
}

fn assert_creation_denial(error: &HandError, status: u16, category: &str) {
    let root = error.root_cause();
    assert!(
        matches!(root, HandError::Forbidden) && status == 403
            || matches!(root,HandError::UpstreamStatus(code) if *code==status)
    );
    let message = error.to_string();
    for marker in [
        "github.create.submit",
        "FIXTURE:CREATE",
        "retry_after_seconds=15",
        category,
        "inspect the exact destination",
    ] {
        assert!(message.contains(marker), "{message}");
    }
    assert!(!message.contains("fixture-sensitive-body"));
    assert!(!message.contains("fixture-secret-token"));
}

async fn check_creation_denial(
    provider: &GitHub,
    account: &ResolvedAccount,
    name: &str,
    status: u16,
    category: &str,
) {
    let operation = CreateOperation::parse(
        Provider::GitHub,
        json!({
            "account_id":"fixture","owner":"me","name":name
        }),
    )
    .unwrap();
    let error = provider
        .create(account.clone(), operation)
        .await
        .expect_err("fixture denial");
    assert_creation_denial(&error, status, category);
}

async fn verify_creation_denials(provider: &GitHub, account: &ResolvedAccount) {
    for (name, status, category) in [
        ("denied", 403, "integration_access_denied"),
        ("primary", 403, "reported quota exhausted"),
        ("secondary", 403, "reported_secondary_rate_limit"),
        ("missing", 404, "HTTP 404"),
        ("conflict", 422, "HTTP 422"),
        ("uncertain", 502, "HTTP 502"),
    ] {
        check_creation_denial(provider, account, name, status, category).await;
    }
}

#[tokio::test]
async fn create_rejection_matrix_preserves_phase_and_rate_evidence_without_replay() {
    let submissions: CapturedRequests = Arc::new(Mutex::new(Vec::new()));
    let (provider, server) = serve_provider(denied_creation_router(submissions.clone())).await;
    verify_creation_denials(&provider, &denied_creation_account()).await;
    assert_eq!(submissions.lock().unwrap().len(), 6);
    server.abort();
}
