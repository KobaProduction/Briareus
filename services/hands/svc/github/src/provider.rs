use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

mod accounts;
mod ci;
mod collaboration;
mod history;
mod identity;
mod local_git;
mod mutation;
mod provision;
mod read;
mod review;

use briareus_git::{
    accounts::AccountOperation,
    application::SourceControlProvider,
    ci::CiOperation,
    collaboration::Collaboration,
    domain::{AcceptedFork, ForkResult, ForkTarget, Provider},
    local_git::LocalOperation,
    mutation::MutationOperation,
    provision::CreateOperation,
    read::{GITHUB_READS, ReadOperation},
    review::ReviewOperation,
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ResolvedAccount, http::ApiSegment::Literal,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

const API_VERSION: &str = "2026-03-10";

pub struct GitHub {
    origin: String,
    public_reader_account: String,
    public_allow_anonymous_fallback: bool,
    protected_branches: BTreeSet<String>,
    server_push: Option<briareus_git::local_git::ServerPush>,
    workspace_root: std::path::PathBuf,
    rates: accounts::RateState,
    http_cache: briareus_hand_core::ProviderHttpCache,
    installation_tokens: tokio::sync::Mutex<std::collections::VecDeque<CachedInstallation>>,
    required_checks: Vec<String>,
    required_reviewers: Vec<String>,
}

impl Default for GitHub {
    fn default() -> Self {
        Self {
            origin: "https://api.github.com".into(),
            public_reader_account: String::new(),
            public_allow_anonymous_fallback: true,
            protected_branches: BTreeSet::new(),
            server_push: None,
            workspace_root: std::path::PathBuf::from("/workspace"),
            rates: accounts::RateState::default(),
            http_cache: Default::default(),
            installation_tokens: Default::default(),
            required_checks: vec!["test".into(), "docker".into()],
            required_reviewers: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct Identity {
    login: String,
    #[serde(rename = "type")]
    kind: OwnerKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
enum OwnerKind {
    User,
    Organization,
}

#[derive(Deserialize)]
struct Installation {
    id: u64,
    account: Identity,
    #[serde(default)]
    repository_selection: String,
}

#[derive(Clone, Deserialize)]
struct AccessToken {
    token: String,
    expires_at: String,
    #[serde(default)]
    permissions: serde_json::Map<String, Value>,
}

struct CachedInstallation {
    account: ResolvedAccount,
    installation_id: u64,
    token: AccessToken,
    expires_at: time::OffsetDateTime,
}
impl CachedInstallation {
    fn account_matches(&self, a: &ResolvedAccount) -> bool {
        self.account.id == a.id
            && self.account.provider == a.provider
            && self.account.auth_type == a.auth_type
            && self.account.external_id == a.external_id
            && self.account.updated_at == a.updated_at
            && self.account.credential == a.credential
            && self.account.base_url == a.base_url
            && self.account.verify_tls == a.verify_tls
            && self.account.ca_cert_pem == a.ca_cert_pem
    }
}

#[derive(Deserialize)]
struct ForkReply {
    id: u64,
    full_name: String,
    html_url: Option<String>,
    private: bool,
    fork: bool,
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    iat: u64,
    exp: u64,
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, HandError> {
    serde_json::from_value(value).map_err(|_| HandError::InvalidResponse)
}

fn app_jwt(account: &ResolvedAccount) -> Result<String, HandError> {
    let app_id = account
        .external_id
        .as_deref()
        .filter(|id| {
            id.bytes().all(|c| c.is_ascii_digit()) && id.parse::<u64>().is_ok_and(|n| n > 0)
        })
        .ok_or(HandError::Configuration)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| HandError::Configuration)?
        .as_secs();
    let pem = account.credential.replace("\\n", "\n");
    let key =
        EncodingKey::from_rsa_pem(pem.trim().as_bytes()).map_err(|_| HandError::Configuration)?;
    encode(
        &Header::new(Algorithm::RS256),
        &Claims {
            iss: app_id,
            iat: now.saturating_sub(60),
            exp: now + 540,
        },
        &key,
    )
    .map_err(|_| HandError::Configuration)
}

impl Installation {
    fn validate(self, expected: &str, require_all: bool) -> Result<Self, HandError> {
        if self.id == 0 || !self.account.login.eq_ignore_ascii_case(expected) {
            return Err(HandError::InvalidResponse);
        }
        if require_all && self.repository_selection != "all" {
            return Err(HandError::Invalid(
                "destination App installation must cover all repositories".into(),
            ));
        }
        Ok(self)
    }
}

impl GitHub {
    /// Local provider fixture only; the production GitHub origin remains fixed.
    pub fn with_fixture_origin(mut self, origin: &str) -> Result<Self, HandError> {
        let parsed = reqwest::Url::parse(origin).map_err(|_| HandError::Configuration)?;
        if parsed.scheme() != "http"
            || !matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]"))
            || parsed.path() != "/"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(HandError::Configuration);
        }
        self.origin = origin.to_owned();
        Ok(self)
    }

    pub fn with_server_push(mut self, executor: briareus_git::local_git::ServerPush) -> Self {
        self.server_push = Some(executor);
        self
    }

    pub fn with_workspace_root(mut self, root: std::path::PathBuf) -> Self {
        self.workspace_root = root;
        self
    }

    pub fn with_read_settings(
        mut self,
        public_reader_account: String,
        public_allow_anonymous_fallback: bool,
        protected_branches: BTreeSet<String>,
    ) -> Self {
        self.public_reader_account = public_reader_account;
        self.public_allow_anonymous_fallback = public_allow_anonymous_fallback;
        self.protected_branches = protected_branches;
        self
    }

    pub fn with_review_settings(mut self, checks: Vec<String>, reviewers: Vec<String>) -> Self {
        self.required_checks = checks;
        self.required_reviewers = reviewers.into_iter().map(|x| x.to_lowercase()).collect();
        self
    }

    fn headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("user-agent", HeaderValue::from_static("Briareus"));
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static(API_VERSION),
        );
        headers
    }

    fn client(&self, token: &str) -> Result<JsonHttp, HandError> {
        JsonHttp::with_headers(
            &self.origin,
            "Authorization",
            &format!("Bearer {token}"),
            true,
            None,
            Self::headers(),
        )
        .map(|http| http.with_provider_scope("github"))
    }

    async fn installation_token(
        &self,
        account: &ResolvedAccount,
        jwt: &JsonHttp,
        installation_id: u64,
        force_refresh: bool,
    ) -> Result<AccessToken, HandError> {
        if installation_id == 0 {
            return Err(HandError::InvalidResponse);
        }
        if !account.enabled || account.credential.trim().is_empty() {
            return Err(HandError::AccountUnavailable);
        }
        // Serialize bounded token issuance, not repository/API requests. Every
        // caller resolves current account authority before this method.
        let mut cache = self.installation_tokens.lock().await;
        let now = time::OffsetDateTime::now_utc() + time::Duration::seconds(60);
        cache.retain(|entry| {
            entry.expires_at > now
                && (entry.account.id != account.id || entry.account_matches(account))
        });
        if let Some(index) = cache.iter().position(|entry| {
            entry.account_matches(account) && entry.installation_id == installation_id
        }) {
            let entry = cache.remove(index).ok_or(HandError::Configuration)?;
            if !force_refresh {
                let token = entry.token.clone();
                cache.push_back(entry);
                return Ok(token);
            }
        }
        let id = installation_id.to_string();
        let token: AccessToken = decode(
            jwt.json(
                Method::POST,
                &["app", "installations", &id, "access_tokens"],
                &[],
                None,
            )
            .await?,
        )?;
        let expires_at = time::OffsetDateTime::parse(
            &token.expires_at,
            &time::format_description::well_known::Rfc3339,
        )
        .map_err(|_| HandError::InvalidResponse)?;
        if token.token.is_empty() || expires_at <= time::OffsetDateTime::now_utc() {
            return Err(HandError::InvalidResponse);
        }
        if expires_at > now {
            if cache.len() >= 64 {
                cache.pop_front();
            }
            cache.push_back(CachedInstallation {
                account: account.clone(),
                installation_id,
                token: token.clone(),
                expires_at,
            });
        }
        Ok(token)
    }

    async fn installation_client(
        &self,
        account: &ResolvedAccount,
        jwt: &JsonHttp,
        id: u64,
    ) -> Result<JsonHttp, HandError> {
        let token = self.installation_token(account, jwt, id, false).await?;
        self.scoped_client(account, "installation", &token.token)
    }

    async fn owner_installation(
        http: &JsonHttp,
        owner: &str,
        require_all: bool,
    ) -> Result<Installation, HandError> {
        let mut last_missing = None;
        for route in ["users", "orgs"] {
            match http
                .json(Method::GET, &[route, owner, "installation"], &[], None)
                .await
            {
                Err(error) if matches!(error.root_cause(), HandError::UpstreamStatus(404)) => {
                    last_missing = Some(error);
                }
                result => return decode::<Installation>(result?)?.validate(owner, require_all),
            }
        }
        Err(last_missing.unwrap_or(HandError::AccountUnavailable))
    }

    async fn user_authority(
        &self,
        account: &ResolvedAccount,
        owner: &str,
    ) -> Result<(JsonHttp, OwnerKind), HandError> {
        let http = self.scoped_client(account, "user_token", account.credential.trim())?;
        let user: Identity = decode(
            http.with_provisioning_context(
                "github.provision.user_identity",
                "verify the explicitly selected user credential",
            )
            .json(Method::GET, &["user"], &[], None)
            .await?,
        )?;
        if user.login.is_empty() || user.kind != OwnerKind::User {
            return Err(HandError::InvalidResponse.at_provisioning_phase(
                "github.provision.user_identity",
                "verify the explicitly selected user credential",
            ));
        }
        let kind = if user.login.eq_ignore_ascii_case(owner) {
            OwnerKind::User
        } else {
            // A different account is not necessarily an organization.
            // Never route another personal owner to the authenticated user's namespace.
            let destination: Identity = decode(
                http.with_provisioning_context(
                    "github.provision.destination_owner",
                    "verify the exact destination and its owner type",
                )
                .json(Method::GET, &["users", owner], &[], None)
                .await?,
            )?;
            if !destination.login.eq_ignore_ascii_case(owner) {
                return Err(HandError::InvalidResponse);
            }
            if destination.kind != OwnerKind::Organization {
                return Err(HandError::Invalid(
                    "another personal destination requires that user's authorized credential"
                        .into(),
                )
                .at_provisioning_phase(
                    "github.provision.destination_owner",
                    "do not switch accounts automatically",
                ));
            }
            OwnerKind::Organization
        };
        Ok((http, kind))
    }

    async fn fork_authority(
        &self,
        account: &ResolvedAccount,
        target: &ForkTarget,
        owner: &str,
        repository: &str,
    ) -> Result<(JsonHttp, OwnerKind), HandError> {
        match account.auth_type.as_str() {
            "github_token" => self.user_authority(account, target.namespace()).await,
            "github_app" => {
                let jwt = self.jwt_client(account)?;
                const SOURCE_HINT: &str = "verify the selected App installation covers the source; public read access does not authorize a fork; use an explicitly authorized user token or a manual fork if unavailable";
                const DESTINATION_HINT: &str = "verify the destination App installation covers all repositories; use an explicitly authorized user credential or manual fork otherwise";
                let source = decode::<Installation>(
                    jwt.with_provisioning_context("github.fork.source_installation", SOURCE_HINT)
                        .json(
                            Method::GET,
                            &["repos", owner, repository, "installation"],
                            &[],
                            None,
                        )
                        .await?,
                )
                .and_then(|v| v.validate(owner, false))
                .map_err(|e| {
                    e.at_provisioning_phase("github.fork.source_installation", SOURCE_HINT)
                })?;
                let destination = Self::owner_installation(
                    &jwt.with_provisioning_context(
                        "github.fork.destination_installation",
                        DESTINATION_HINT,
                    ),
                    target.namespace(),
                    true,
                )
                .await
                .map_err(|e| {
                    e.at_provisioning_phase(
                        "github.fork.destination_installation",
                        DESTINATION_HINT,
                    )
                })?;
                if destination.account.kind == OwnerKind::User && source.id != destination.id {
                    return Err(HandError::Invalid(
                        "fork into a different personal installation requires a user token for that destination".into(),
                    ).at_provisioning_phase("github.fork.destination_installation", DESTINATION_HINT));
                }
                Ok((
                    self.installation_client(
                        account,
                        &jwt.with_provisioning_context(
                            "github.fork.installation_token",
                            "verify selected App source installation token authority",
                        ),
                        source.id,
                    )
                    .await
                    .map_err(|e| {
                        e.at_provisioning_phase(
                            "github.fork.installation_token",
                            "verify selected App source installation token authority",
                        )
                    })?,
                    destination.account.kind,
                ))
            }
            _ => Err(HandError::Invalid(
                "unsupported GitHub authentication for fork".into(),
            )),
        }
    }
}

impl SourceControlProvider for GitHub {
    fn workflow_skill(&self) -> &'static str {
        include_str!("skills/github-repository-workflow/SKILL.md")
    }
    fn source_fingerprint(&self) -> &'static str {
        env!("BRIAREUS_SOURCE_VERSION")
    }

    fn provider(&self) -> Provider {
        Provider::GitHub
    }

    fn read_tools(&self) -> &'static [&'static str] {
        GITHUB_READS
    }

    async fn read<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReadOperation,
    ) -> Result<Value, HandError> {
        self.read_repository(directory, operation).await
    }

    async fn collaborate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        self.collaborate_repository(directory, operation).await
    }

    async fn ci<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: CiOperation,
    ) -> Result<Value, HandError> {
        self.ci_repository(directory, operation).await
    }

    async fn review<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReviewOperation,
    ) -> Result<Value, HandError> {
        self.review_repository(directory, operation).await
    }

    async fn account<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: AccountOperation,
    ) -> Result<Value, HandError> {
        self.account_operation(directory, operation).await
    }

    async fn mutate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: MutationOperation,
    ) -> Result<Value, HandError> {
        self.mutate_repository(directory, operation).await
    }

    async fn local_git<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: LocalOperation,
        identity: &briareus_git::policy::CommitIdentity,
    ) -> Result<Value, HandError> {
        self.local_repository(directory, operation, identity).await
    }

    async fn create(
        &self,
        account: ResolvedAccount,
        operation: CreateOperation,
    ) -> Result<Value, HandError> {
        let CreateOperation::GitHub(input) = operation else {
            return Err(HandError::Configuration);
        };
        self.create_repository(account, input).await
    }

    async fn fork(
        &self,
        account: ResolvedAccount,
        target: ForkTarget,
    ) -> Result<ForkResult, HandError> {
        if account.provider != "github" || !account.enabled || account.credential.trim().is_empty()
        {
            return Err(HandError::AccountUnavailable);
        }
        let (owner, repository) = target
            .source()
            .split_once('/')
            .ok_or(HandError::Configuration)?;
        let (http, kind) = self
            .fork_authority(&account, &target, owner, repository)
            .await?;
        let mut payload = json!({"name":target.name(), "default_branch_only":false});
        if kind == OwnerKind::Organization {
            payload["organization"] = json!(target.namespace());
        }
        let response = http
            .with_provisioning_context("github.fork.submit",
                "verify source Contents read and Repository creation or Administration write, destination policy and rate-limit evidence; inspect the exact destination before retrying")
            .json_response(
                Method::POST,
                &[
                    Literal("repos"),
                    Literal(owner),
                    Literal(repository),
                    Literal("forks"),
                ],
                &[],
                Some(&payload),
            )
            .await?;
        let result: ForkReply = decode(response.body)?;
        if response.status != 202 || !result.fork {
            return Err(HandError::InvalidResponse);
        }
        let fork = AcceptedFork::new(
            &target,
            &account.id,
            result.full_name,
            result.id,
            result.html_url,
            false,
            "Fork accepted; verify destination and Git object readiness before checkout.",
        )?;
        Ok(ForkResult::GitHub {
            fork,
            private: result.private,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::StatusCode,
        routing::{get, post},
    };
    use briareus_git::domain::ForkInput;
    use std::sync::{Arc, Mutex};

    #[test]
    fn actual_installation_type_is_authoritative_and_owner_is_exact() {
        let fixture = json!({"id":99,"repository_selection":"all",
            "account":{"login":"team","type":"Organization"}});
        let installation = decode::<Installation>(fixture.clone())
            .unwrap()
            .validate("TEAM", true)
            .unwrap();
        assert!(installation.account.kind == OwnerKind::Organization);
        assert!(
            decode::<Installation>(fixture.clone())
                .unwrap()
                .validate("another", true)
                .is_err()
        );
        let mut selected = fixture;
        selected["repository_selection"] = json!("selected");
        assert!(
            decode::<Installation>(selected)
                .unwrap()
                .validate("team", true)
                .is_err()
        );
    }

    #[tokio::test]
    async fn capabilities_distinguish_app_ceiling_from_installation_permissions() {
        use rsa::{
            RsaPrivateKey,
            pkcs8::{EncodePrivateKey, LineEnding},
        };
        struct Directory(ResolvedAccount);
        impl AccountDirectory for Directory {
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
        let pem = RsaPrivateKey::new(&mut rand::thread_rng(), 2048)
            .unwrap()
            .to_pkcs8_pem(LineEnding::LF)
            .unwrap();
        let directory = Directory(
            serde_json::from_value(json!({
                "id":"fixture", "alias":"fixture", "provider":"github", "auth_type":"github_app",
                "external_id":"123", "base_url":"https://api.github.com", "credential":pem.as_str()
            }))
            .unwrap(),
        );
        let router = Router::new()
            .route("/app", get(|| async { Json(json!({"slug":"fixture","permissions":{"repository_creation":"write","administration":"write"}})) }))
            .route("/repos/team/one/installation", get(|| async { Json(json!({"id":42})) }))
            .route("/repos/team/two/installation", get(|| async { Json(json!({"id":43})) }))
            .route("/repos/team/three/installation", get(|| async { Json(json!({"id":44})) }))
            .route("/app/installations/42/access_tokens", post(|| async { Json(json!({"token":"fixture-install-token-one","expires_at":"2030-01-01T00:00:00Z","permissions":{"contents":"write","repository_creation":"read","unrelated":"secret-marker"}})) }))
            .route("/app/installations/43/access_tokens", post(|| async { Json(json!({"token":"fixture-install-token-two","expires_at":"2030-01-01T00:00:00Z","permissions":{"contents":"read","repository_creation":"write","administration":"unexpected-sensitive-value"}})) }))
            .route("/app/installations/44/access_tokens", post(|| async { Json(json!({"token":"fixture-install-token-three","expires_at":"2030-01-01T00:00:00Z","permissions":{"contents":"write","administration":"write"}})) }))
            .route("/repos/team/{name}", get(|headers: HeaderMap| async move {
                assert!(headers["authorization"].to_str().unwrap().starts_with("Bearer fixture-install-token-"));
                Json(json!({"private":true,"default_branch":"main"}))
            }))
            .route("/repos/public/repo", get(|headers: HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                Json(json!({"private":false,"default_branch":"main"}))
            }))
            .route("/repos/public/repo/branches", get(|headers: HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                Json(json!([{"name":"main","protected":false,"commit":{"sha":"abc"}}]))
            }))
            .route("/repos/public/repo/issues", get(|| async { Json(json!([])) }))
            .route("/repos/public/repo/pulls", get(|| async { Json(json!([])) }))
            .route("/repos/public/repo/actions/runs", get(|| async { Json(json!({"workflow_runs":[]})) }))
            .route("/users/{login}", get(|axum::extract::Path(login): axum::extract::Path<String>| async move {
                assert_eq!(login, "fixture[bot]");
                Json(json!({"id":123,"type":"Bot"}))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = GitHub {
            origin,
            ..GitHub::default()
        };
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
            let result = provider.account(&directory, operation).await.unwrap();
            assert_eq!(
                result["provider_permissions"]["repository_creation"],
                "write"
            );
            assert_eq!(result["provider_permissions"]["administration"], "write");
            let permissions = &result["repository"]["permissions"];
            assert_eq!(permissions["repository_creation"], creation);
            assert_eq!(permissions["administration"], administration);
            assert_eq!(permissions["contents"], contents);
            let encoded = result.to_string();
            assert!(!encoded.contains("fixture-install-token"));
            assert!(!encoded.contains("secret-marker"));
            assert!(!encoded.contains("unexpected-sensitive-value"));
        }
        let fallback = AccountOperation::parse(
            Provider::GitHub,
            "account_capabilities",
            json!({"account_id":"fixture","repository":"public/repo"}),
        )
        .unwrap();
        let result = provider.account(&directory, fallback).await.unwrap();
        assert_eq!(
            result["provider_permissions"]["repository_creation"],
            "write"
        );
        assert_eq!(result["repository"]["access_mode"], "public_read_fallback");
        assert!(
            result["repository"]["permissions"]
                .get("repository_creation")
                .is_none()
        );
        assert!(
            result["repository"]["permissions"]
                .get("administration")
                .is_none()
        );
        let args = json!({"account_id":"fixture","repository":"public/repo"});
        let read = provider
            .read(
                &directory,
                ReadOperation::parse(Provider::GitHub, "list_branches", args.clone()).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(read["access_mode"], "public_read_fallback");
        assert_eq!(read["branches"][0]["mutation_allowed"], false);
        let collaboration = provider
            .collaborate(
                &directory,
                Collaboration::parse(Provider::GitHub, "list_issues", args.clone()).unwrap(),
            )
            .await
            .unwrap();
        let review = provider
            .review(
                &directory,
                ReviewOperation::parse(Provider::GitHub, "list_pull_requests", args.clone())
                    .unwrap(),
            )
            .await
            .unwrap();
        let ci = provider
            .ci(
                &directory,
                CiOperation::parse(Provider::GitHub, "workflow_runs", args).unwrap(),
            )
            .await
            .unwrap();
        for result in [collaboration, review, ci] {
            assert_eq!(result["access_mode"], "public_read_fallback");
        }
        server.abort();
    }

    #[tokio::test]
    async fn user_token_fork_uses_real_bounded_http_and_exact_destination() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        let creates = Arc::new(Mutex::new(Vec::new()));
        let personal = creates.clone();
        let organization = creates.clone();
        let router = Router::new()
            .route(
                "/user",
                get(|| async { Json(json!({"login":"me","type":"User"})) }),
            )
            .route("/users/team", get(|| async { Json(json!({"login":"team","type":"Organization"})) }))
            .route("/users/other-person", get(|| async { Json(json!({"login":"other-person","type":"User"})) }))
            .route("/user/repos",post(move|headers:HeaderMap,Json(body):Json<Value>|{
                let personal=personal.clone();
                async move {
                    assert_eq!(headers["authorization"],"Bearer synthetic-token");
                    personal.lock().unwrap().push(body);
                    (StatusCode::CREATED,Json(json!({"id":8,"name":"repo","full_name":"me/repo",
                        "owner":{"login":"me"},"private":true,"default_branch":"main"})))
                }
            }))
            .route("/orgs/team/repos",post(move|headers:HeaderMap,Json(body):Json<Value>|{
                let organization=organization.clone();
                async move {
                    assert_eq!(headers["authorization"],"Bearer synthetic-token");
                    let name=body["name"].as_str().unwrap().to_owned();
                    let private=body["private"].as_bool().unwrap();
                    organization.lock().unwrap().push(body);
                    (StatusCode::CREATED,Json(json!({"id":9,"name":name,"full_name":format!("team/{name}"),
                        "owner":{"login":if name=="wrong-owner"{"other"}else{"team"}},"private":private,"default_branch":"main"})))
                }
            }))
            .route(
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
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let account: ResolvedAccount =
            serde_json::from_value(json!({"id":"fixture","alias":"fixture",
            "provider":"github","auth_type":"github_token","base_url":"https://api.github.com",
            "credential":"synthetic-token","enabled":true,"verify_tls":true}))
            .unwrap();
        let target = ForkTarget::parse(
            Provider::GitHub,
            &ForkInput {
                account_id: "fixture".into(),
                repository: "upstream/repo".into(),
                namespace: "team".into(),
                name: "copy".into(),
            },
        )
        .unwrap();
        let provider = GitHub {
            origin,
            ..GitHub::default()
        };
        let result = provider.fork(account.clone(), target).await.unwrap();
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(value["repository"], "team/copy");
        assert_eq!(value["accepted"], true);
        assert_eq!(value["ready"], false);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![json!({"name":"copy","default_branch_only":false,"organization":"team"})]
        );
        let personal = CreateOperation::parse(
            Provider::GitHub,
            json!({"account_id":"fixture","owner":"me","name":"repo"}),
        )
        .unwrap();
        let data = provider.create(account.clone(), personal).await.unwrap();
        assert_eq!(
            data,
            json!({"created":true,"account_id":"fixture","full_name":"me/repo","url":null,"private":true,"default_branch":"main","id":8})
        );
        let org=CreateOperation::parse(Provider::GitHub,json!({"account_id":"fixture","owner":"team","name":"copy","private":false,"auto_init":true,"description":"fixture"})).unwrap();
        let data = provider.create(account.clone(), org).await.unwrap();
        assert_eq!(data["full_name"], "team/copy");
        assert_eq!(data["private"], false);
        let other = CreateOperation::parse(
            Provider::GitHub,
            json!({"account_id":"fixture","owner":"other-person","name":"repo"}),
        )
        .unwrap();
        let error = provider
            .create(account.clone(), other)
            .await
            .expect_err("different personal owner must fail");
        assert!(
            error
                .to_string()
                .contains("github.provision.destination_owner")
        );
        let wrong = CreateOperation::parse(
            Provider::GitHub,
            json!({"account_id":"fixture","owner":"team","name":"wrong-owner"}),
        )
        .unwrap();
        assert!(matches!(
            provider.create(account, wrong).await,
            Err(HandError::InvalidResponse)
        ));
        assert_eq!(
            *creates.lock().unwrap(),
            vec![
                json!({"name":"repo","private":true,"description":"","auto_init":false}),
                json!({"name":"copy","private":false,"description":"fixture","auto_init":true}),
                json!({"name":"wrong-owner","private":true,"description":"","auto_init":false})
            ]
        );
        server.abort();
    }
    #[tokio::test]
    async fn app_fork_signs_jwt_and_does_not_replay_provider_denial() {
        use jsonwebtoken::{DecodingKey, Validation, decode};
        use rsa::{
            RsaPrivateKey, RsaPublicKey,
            pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding},
        };
        let key = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let private_pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
        let public_pem = RsaPublicKey::from(&key)
            .to_public_key_pem(LineEnding::LF)
            .unwrap();
        let verification_key = Arc::new(DecodingKey::from_rsa_pem(public_pem.as_bytes()).unwrap());
        let check_jwt = move |headers: &HeaderMap| {
            let bearer = headers["authorization"]
                .to_str()
                .unwrap()
                .strip_prefix("Bearer ")
                .unwrap();
            let mut validation = Validation::new(Algorithm::RS256);
            validation.set_issuer(&["123"]);
            let claims = decode::<Value>(bearer, &verification_key, &validation)
                .unwrap()
                .claims;
            assert_eq!(claims["iss"], "123");
            assert!(claims["exp"].as_u64().unwrap() > claims["iat"].as_u64().unwrap());
        };
        let source_jwt = check_jwt.clone();
        let create_jwt = check_jwt.clone();
        let create_token_jwt = check_jwt.clone();
        let dest_jwt = check_jwt.clone();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        let router=Router::new()
            .route("/repos/upstream/repo/installation",get(move|headers:HeaderMap|{
                source_jwt(&headers);
                async { Json(json!({"id":42,"repository_selection":"selected","account":{"login":"upstream","type":"User"}})) }
            }))
            .route("/users/team/installation",get(move|headers:HeaderMap|{
                dest_jwt(&headers);
                async { Json(json!({"id":99,"repository_selection":"all","account":{"login":"team","type":"Organization"}})) }
            }))
            .route("/app/installations/42/access_tokens",post(move|headers:HeaderMap|{
                check_jwt(&headers);
                async { (StatusCode::CREATED,Json(json!({"token":"synthetic-installation","expires_at":"2030-01-01T00:00:00Z"}))) }
            }))
            .route("/users/other-team/installation",get(move|headers:HeaderMap|{
                create_jwt(&headers);
                async { Json(json!({"id":100,"repository_selection":"selected","account":{"login":"other-team","type":"Organization"}})) }
            }))
            .route("/app/installations/100/access_tokens",post(move|headers:HeaderMap|{
                create_token_jwt(&headers);
                async { (StatusCode::CREATED,Json(json!({"token":"destination-token","expires_at":"2030-01-01T00:00:00Z"}))) }
            }))
            .route("/orgs/other-team/repos",post(|headers:HeaderMap,Json(body):Json<Value>|async move{
                assert_eq!(headers["authorization"],"Bearer destination-token");
                assert_eq!(body,json!({"name":"new","private":true,"description":"","auto_init":false}));
                (StatusCode::CREATED,Json(json!({"id":12,"name":"new","full_name":"other-team/new","owner":{"login":"other-team"},"private":true,"default_branch":"main"})))
            }))
            .route("/repos/upstream/repo/forks",post(move|headers:HeaderMap,Json(body):Json<Value>|{
                let requests=requests.clone();
                async move{
                    assert_eq!(headers["authorization"],"Bearer synthetic-installation");
                    assert_eq!(headers["x-github-api-version"],API_VERSION);
                    requests.lock().unwrap().push(body);
                    (StatusCode::FORBIDDEN,
                    [("x-github-request-id","TEST:123"),("x-ratelimit-remaining","6947"),
                     ("x-ratelimit-resource","core"),("x-ratelimit-reset","1796500000")],
                    Json(json!({"message":"Resource not accessible by integration","details":"DO-NOT-EXPOSE"})))
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let account:ResolvedAccount=serde_json::from_value(json!({"id":"fixture","alias":"fixture",
            "provider":"github","auth_type":"github_app","base_url":"https://api.github.com",
            "external_id":"123","credential":private_pem.as_str(),"enabled":true,"verify_tls":true})).unwrap();
        let target = ForkTarget::parse(
            Provider::GitHub,
            &ForkInput {
                account_id: "fixture".into(),
                repository: "upstream/repo".into(),
                namespace: "team".into(),
                name: "copy".into(),
            },
        )
        .unwrap();
        let provider = GitHub {
            origin,
            ..GitHub::default()
        };
        let error = provider
            .fork(account.clone(), target)
            .await
            .map(|_| ())
            .expect_err("expected provider rejection")
            .to_string();
        assert!(error.contains("github.fork.submit"), "{error}");
        assert!(error.contains("HTTP 403"), "{error}");
        assert!(error.contains("TEST:123"), "{error}");
        assert!(error.contains("remaining=6947"), "{error}");
        assert!(error.contains("integration_access_denied"), "{error}");
        assert!(!error.contains("DO-NOT-EXPOSE"), "{error}");
        let missing = ForkTarget::parse(
            Provider::GitHub,
            &ForkInput {
                account_id: "fixture".into(),
                repository: "upstream/not-installed".into(),
                namespace: "team".into(),
                name: "copy".into(),
            },
        )
        .unwrap();
        let error = provider
            .fork(account.clone(), missing)
            .await
            .map(|_| ())
            .expect_err("expected provider rejection")
            .to_string();
        assert!(error.contains("github.fork.source_installation"), "{error}");
        assert!(error.contains("HTTP 404"), "{error}");
        assert!(error.contains("public read"), "{error}");
        let selected = ForkTarget::parse(
            Provider::GitHub,
            &ForkInput {
                account_id: "fixture".into(),
                repository: "upstream/repo".into(),
                namespace: "other-team".into(),
                name: "copy".into(),
            },
        )
        .unwrap();
        let error = provider
            .fork(account.clone(), selected)
            .await
            .map(|_| ())
            .expect_err("expected provider rejection")
            .to_string();
        assert!(
            error.contains("github.fork.destination_installation"),
            "{error}"
        );
        assert!(error.contains("all repositories"), "{error}");
        let operation = CreateOperation::parse(
            Provider::GitHub,
            json!({"account_id":"fixture","owner":"other-team","name":"new"}),
        )
        .unwrap();
        let result = provider.create(account, operation).await.unwrap();
        assert_eq!(result["full_name"], "other-team/new");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![json!({"name":"copy","default_branch_only":false,"organization":"team"})]
        );
        server.abort();
    }
}

#[cfg(test)]
#[path = "../../../../../shared/git/tests/support/replay.rs"]
mod parity_support;

#[cfg(test)]
#[tokio::test]
async fn provider_wire_contracts() {
    parity_support::replay(
        Provider::GitHub,
        |origin| GitHub {
            origin: origin.to_owned(),
            protected_branches: BTreeSet::from(["release".into()]),
            ..GitHub::default()
        },
        include_str!("../../../../../shared/git/tests/reference/github.json"),
    )
    .await;
}

#[cfg(test)]
#[tokio::test]
async fn installation_token_cache_reuses_only_current_unexpired_authority() {
    use axum::{Json, Router, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let router=Router::new().route("/app/installations/42/access_tokens",post(move||{
        let calls=calls.clone();
        async move {
            let n=calls.fetch_add(1,Ordering::SeqCst)+1;
            Json(json!({"token":format!("synthetic-installation-{n}"),"expires_at":"2030-01-01T00:00:00Z","permissions":{"contents":"write"}}))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let provider = GitHub {
        origin,
        ..GitHub::default()
    };
    let jwt = provider.client("synthetic-jwt").unwrap();
    let mut account:ResolvedAccount=serde_json::from_value(json!({"id":"fixture","alias":"fixture","provider":"github",
        "auth_type":"github_app","base_url":"https://api.github.com","external_id":"123","credential":"synthetic-key",
        "enabled":true,"updated_at":"revision-1","verify_tls":true})).unwrap();
    let first = provider
        .installation_token(&account, &jwt, 42, false)
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        provider.installation_token(&account, &jwt, 42, false),
        provider.installation_token(&account, &jwt, 42, false)
    );
    assert_eq!(a.unwrap().token, first.token);
    assert_eq!(b.unwrap().token, first.token);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let refreshed = provider
        .installation_token(&account, &jwt, 42, true)
        .await
        .unwrap();
    assert_ne!(refreshed.token, first.token);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    account.updated_at = "revision-2".into();
    let changed = provider
        .installation_token(&account, &jwt, 42, false)
        .await
        .unwrap();
    assert_ne!(changed.token, refreshed.token);
    assert_eq!(count.load(Ordering::SeqCst), 3);
    account.external_id = Some("124".into());
    provider
        .installation_token(&account, &jwt, 42, false)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 4);
    account.credential = "rotated-synthetic-key".into();
    provider
        .installation_token(&account, &jwt, 42, false)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 5);
    {
        let mut cache = provider.installation_tokens.lock().await;
        assert_eq!(cache.len(), 1);
        cache[0].expires_at = time::OffsetDateTime::now_utc() + time::Duration::seconds(15);
    }
    provider
        .installation_token(&account, &jwt, 42, false)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 6);
    account.enabled = false;
    assert!(matches!(
        provider.installation_token(&account, &jwt, 42, false).await,
        Err(HandError::AccountUnavailable)
    ));
    assert_eq!(count.load(Ordering::SeqCst), 6);
    server.abort();
}

#[cfg(test)]
#[tokio::test]
async fn native_mcp_workflow_policy_and_audit_contract() {
    parity_support::surface(
        Provider::GitHub,
        |origin| GitHub {
            origin: origin.to_owned(),
            ..GitHub::default()
        },
        include_str!("../tests/mcp_catalog.json"),
        include_str!("../tests/workflow_contract.json"),
    )
    .await;
}

#[cfg(test)]
#[tokio::test]
async fn create_rejection_matrix_preserves_phase_and_rate_evidence_without_replay() {
    use axum::{
        Json, Router,
        http::StatusCode,
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};
    let submissions = Arc::new(Mutex::new(Vec::new()));
    let recorded = submissions.clone();
    let router = Router::new()
        .route(
            "/user",
            get(|| async { Json(json!({"login":"me","type":"User"})) }),
        )
        .route(
            "/user/repos",
            post(move |Json(body): Json<Value>| {
                let recorded = recorded.clone();
                async move {
                    let name = body["name"].as_str().unwrap().to_owned();
                    recorded.lock().unwrap().push(name.clone());
                    let (status, remaining, message) = match name.as_str() {
                        "denied" => (
                            StatusCode::FORBIDDEN,
                            "6947",
                            "Resource not accessible by integration",
                        ),
                        "primary" => (StatusCode::FORBIDDEN, "0", "Rate limit exceeded"),
                        "secondary" => (
                            StatusCode::FORBIDDEN,
                            "6947",
                            "You have exceeded a secondary rate limit",
                        ),
                        "missing" => (StatusCode::NOT_FOUND, "6947", "Not Found"),
                        "conflict" => (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "6947",
                            "Validation Failed",
                        ),
                        _ => (StatusCode::BAD_GATEWAY, "6947", "Uncertain outcome"),
                    };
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
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let account: ResolvedAccount = serde_json::from_value(json!({"id":"fixture","alias":"fixture",
        "provider":"github","auth_type":"github_token","base_url":"https://api.github.com",
        "credential":"fixture-secret-token","enabled":true,"verify_tls":true}))
    .unwrap();
    let provider = GitHub {
        origin,
        ..GitHub::default()
    };
    let cases = [
        ("denied", 403, "integration_access_denied"),
        ("primary", 403, "reported quota exhausted"),
        ("secondary", 403, "reported_secondary_rate_limit"),
        ("missing", 404, "HTTP 404"),
        ("conflict", 422, "HTTP 422"),
        ("uncertain", 502, "HTTP 502"),
    ];
    for (name, status, category) in cases {
        let input = CreateOperation::parse(
            Provider::GitHub,
            json!({"account_id":"fixture","owner":"me","name":name}),
        )
        .unwrap();
        let error = provider
            .create(account.clone(), input)
            .await
            .expect_err("fixture denial");
        assert!(
            matches!(error.root_cause(), HandError::Forbidden) && status == 403
                || matches!(error.root_cause(), HandError::UpstreamStatus(code) if *code==status)
        );
        let message = error.to_string();
        for expected in [
            "github.create.submit",
            "FIXTURE:CREATE",
            "retry_after_seconds=15",
            category,
            "inspect the exact destination",
        ] {
            assert!(message.contains(expected), "{message}");
        }
        assert!(!message.contains("fixture-sensitive-body"));
        assert!(!message.contains("fixture-secret-token"));
    }
    assert_eq!(submissions.lock().unwrap().len(), cases.len());
    server.abort();
}
