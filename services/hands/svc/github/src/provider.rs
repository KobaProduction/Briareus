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
    AccountDirectory, HandError, JsonHttp, ResolvedAccount,
    http::{ApiSegment::Literal, ProviderRequestHeaders},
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

fn installation_id(response: &Value) -> Result<u64, HandError> {
    response["id"].as_u64().ok_or(HandError::InvalidResponse)
}

fn app_id(account: &ResolvedAccount) -> Result<&str, HandError> {
    account
        .external_id
        .as_deref()
        .filter(|id| {
            id.bytes().all(|byte| byte.is_ascii_digit())
                && id.parse::<u64>().is_ok_and(|value| value > 0)
        })
        .ok_or(HandError::Configuration)
}

#[cfg(test)]
mod authority_contracts {
    use super::*;

    #[test]
    fn app_id_requires_provider_assigned_positive_number() {
        let account: ResolvedAccount = serde_json::from_value(json!({
            "id":"a","alias":"a","provider":"github","auth_type":"github_app",
            "base_url":"https://api.github.com","credential":"local",
            "ca_cert_pem":null,"external_id":"123"
        }))
        .unwrap();
        assert_eq!(app_id(&account).unwrap(), "123");
        let account = ResolvedAccount {
            external_id: Some("0".into()),
            ..account
        };
        assert!(app_id(&account).is_err());
    }
}

fn app_signing_key(account: &ResolvedAccount) -> Result<EncodingKey, HandError> {
    let pem = account.credential.replace("\\n", "\n");
    EncodingKey::from_rsa_pem(pem.trim().as_bytes()).map_err(|_| HandError::Configuration)
}

fn retain_active_tokens(
    cache: &mut std::collections::VecDeque<CachedInstallation>,
    account: &ResolvedAccount,
    now: time::OffsetDateTime,
) {
    cache.retain(|entry| {
        entry.expires_at > now && (entry.account.id != account.id || entry.account_matches(account))
    });
}

fn take_cached_token(
    cache: &mut std::collections::VecDeque<CachedInstallation>,
    account: &ResolvedAccount,
    id: u64,
    force_refresh: bool,
) -> Result<Option<AccessToken>, HandError> {
    let index = cache
        .iter()
        .position(|entry| entry.account_matches(account) && entry.installation_id == id);
    let Some(index) = index else {
        return Ok(None);
    };
    let entry = cache.remove(index).ok_or(HandError::Configuration)?;
    if force_refresh {
        return Ok(None);
    }
    let token = entry.token.clone();
    cache.push_back(entry);
    Ok(Some(token))
}

fn confirmed_token_expiration(token: &AccessToken) -> Result<time::OffsetDateTime, HandError> {
    let expires_at = time::OffsetDateTime::parse(
        &token.expires_at,
        &time::format_description::well_known::Rfc3339,
    )
    .map_err(|_| HandError::InvalidResponse)?;
    if token.token.is_empty() || expires_at <= time::OffsetDateTime::now_utc() {
        return Err(HandError::InvalidResponse);
    }
    Ok(expires_at)
}

fn admit_installation_token(account: &ResolvedAccount, id: u64) -> Result<(), HandError> {
    if id == 0 {
        return Err(HandError::InvalidResponse);
    }
    if !account.enabled || account.credential.trim().is_empty() {
        return Err(HandError::AccountUnavailable);
    }
    Ok(())
}

fn cached_token(
    account: &ResolvedAccount,
    installation_id: u64,
    token: AccessToken,
    expires_at: time::OffsetDateTime,
) -> CachedInstallation {
    CachedInstallation {
        account: account.clone(),
        installation_id,
        token,
        expires_at,
    }
}

async fn issue_installation_token(
    jwt: &JsonHttp,
    id: u64,
) -> Result<(AccessToken, time::OffsetDateTime), HandError> {
    let id = id.to_string();
    let token: AccessToken = decode(
        jwt.json(
            Method::POST,
            &["app", "installations", &id, "access_tokens"],
            &[],
            None,
        )
        .await?,
    )?;
    let expires_at = confirmed_token_expiration(&token)?;
    Ok((token, expires_at))
}

fn remember_token(
    cache: &mut std::collections::VecDeque<CachedInstallation>,
    entry: CachedInstallation,
    now: time::OffsetDateTime,
) {
    if entry.expires_at <= now {
        return;
    }
    if cache.len() >= 64 {
        cache.pop_front();
    }
    cache.push_back(entry);
}

fn app_jwt(account: &ResolvedAccount) -> Result<String, HandError> {
    let app_id = app_id(account)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| HandError::Configuration)?
        .as_secs();
    let key = app_signing_key(account)?;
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

const FORK_SOURCE_HINT: &str = "verify the selected App installation covers the source; public read access does not authorize a fork; use an explicitly authorized user token or a manual fork if unavailable";
const FORK_DESTINATION_HINT: &str = "verify the destination App installation covers all repositories; use an explicitly authorized user credential or manual fork otherwise";

fn validate_fork_installations(
    source: &Installation,
    destination: &Installation,
) -> Result<(), HandError> {
    if destination.account.kind == OwnerKind::User && source.id != destination.id {
        return Err(HandError::Invalid(
            "fork into a different personal installation requires a user token for that destination"
                .into(),
        ).at_provisioning_phase("github.fork.destination_installation", FORK_DESTINATION_HINT));
    }
    Ok(())
}

impl GitHub {
    async fn fork_source_installation(
        &self,
        jwt: &JsonHttp,
        owner: &str,
        repo: &str,
    ) -> Result<Installation, HandError> {
        decode::<Installation>(
            jwt.with_provisioning_context("github.fork.source_installation", FORK_SOURCE_HINT)
                .json(
                    Method::GET,
                    &["repos", owner, repo, "installation"],
                    &[],
                    None,
                )
                .await?,
        )
        .and_then(|install| install.validate(owner, false))
        .map_err(|error| {
            error.at_provisioning_phase("github.fork.source_installation", FORK_SOURCE_HINT)
        })
    }

    async fn fork_destination_installation(
        &self,
        jwt: &JsonHttp,
        target: &ForkTarget,
    ) -> Result<Installation, HandError> {
        Self::owner_installation(
            &jwt.with_provisioning_context(
                "github.fork.destination_installation",
                FORK_DESTINATION_HINT,
            ),
            target.namespace(),
            true,
        )
        .await
        .map_err(|error| {
            error.at_provisioning_phase(
                "github.fork.destination_installation",
                FORK_DESTINATION_HINT,
            )
        })
    }

    async fn source_fork_client(
        &self,
        account: &ResolvedAccount,
        jwt: &JsonHttp,
        installation_id: u64,
    ) -> Result<JsonHttp, HandError> {
        const PHASE: &str = "github.fork.installation_token";
        const HINT: &str = "verify selected App source installation token authority";
        self.installation_client(
            account,
            &jwt.with_provisioning_context(PHASE, HINT),
            installation_id,
        )
        .await
        .map_err(|error| error.at_provisioning_phase(PHASE, HINT))
    }

    async fn app_fork_authority(
        &self,
        account: &ResolvedAccount,
        target: &ForkTarget,
        owner: &str,
        repository: &str,
    ) -> Result<(JsonHttp, OwnerKind), HandError> {
        let jwt = self.jwt_client(account)?;
        let source = self
            .fork_source_installation(&jwt, owner, repository)
            .await?;
        let destination = self.fork_destination_installation(&jwt, target).await?;
        validate_fork_installations(&source, &destination)?;
        let http = self.source_fork_client(account, &jwt, source.id).await?;
        Ok((http, destination.account.kind))
    }

    async fn destination_identity(
        &self,
        http: &JsonHttp,
        owner: &str,
    ) -> Result<Identity, HandError> {
        decode(
            http.with_provisioning_context(
                "github.provision.destination_owner",
                "verify the exact destination and its owner type",
            )
            .json(Method::GET, &["users", owner], &[], None)
            .await?,
        )
    }

    async fn selected_user_identity(&self, http: &JsonHttp) -> Result<Identity, HandError> {
        let identity: Identity = decode(
            http.with_provisioning_context(
                "github.provision.user_identity",
                "verify the explicitly selected user credential",
            )
            .json(Method::GET, &["user"], &[], None)
            .await?,
        )?;
        if identity.login.is_empty() || identity.kind != OwnerKind::User {
            return Err(HandError::InvalidResponse.at_provisioning_phase(
                "github.provision.user_identity",
                "verify the explicitly selected user credential",
            ));
        }
        Ok(identity)
    }

    async fn user_destination_kind(
        &self,
        http: &JsonHttp,
        owner: &str,
    ) -> Result<OwnerKind, HandError> {
        let destination = self.destination_identity(http, owner).await?;
        if !destination.login.eq_ignore_ascii_case(owner) {
            return Err(HandError::InvalidResponse);
        }
        if destination.kind != OwnerKind::Organization {
            return Err(HandError::Invalid(
                "another personal destination requires that user's authorized credential".into(),
            )
            .at_provisioning_phase(
                "github.provision.destination_owner",
                "do not switch accounts automatically",
            ));
        }
        Ok(OwnerKind::Organization)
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
            ProviderRequestHeaders::new("Authorization", &format!("Bearer {token}"))
                .with_defaults(Self::headers()),
            true,
            None,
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
        admit_installation_token(account, installation_id)?;
        let mut cache = self.installation_tokens.lock().await;
        let now = time::OffsetDateTime::now_utc() + time::Duration::seconds(60);
        retain_active_tokens(&mut cache, account, now);
        if let Some(token) = take_cached_token(&mut cache, account, installation_id, force_refresh)?
        {
            return Ok(token);
        }
        let (token, expires_at) = issue_installation_token(jwt, installation_id).await?;
        remember_token(
            &mut cache,
            cached_token(account, installation_id, token.clone(), expires_at),
            now,
        );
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
        let user = self.selected_user_identity(&http).await?;
        let kind = if user.login.eq_ignore_ascii_case(owner) {
            OwnerKind::User
        } else {
            self.user_destination_kind(&http, owner).await?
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
                self.app_fork_authority(account, target, owner, repository)
                    .await
            }
            _ => Err(HandError::Invalid(
                "unsupported GitHub authentication for fork".into(),
            )),
        }
    }
}

fn fork_payload(target: &ForkTarget, kind: OwnerKind) -> Value {
    let mut payload = json!({"name":target.name(),"default_branch_only":false});
    if kind == OwnerKind::Organization {
        payload["organization"] = json!(target.namespace());
    }
    payload
}

impl GitHub {
    async fn send_fork(
        http: &JsonHttp,
        target: &ForkTarget,
        owner: &str,
        repo: &str,
        kind: OwnerKind,
    ) -> Result<briareus_hand_core::http::JsonResponse, HandError> {
        let payload = fork_payload(target, kind);
        http.with_provisioning_context(
        "github.fork.submit",
        "verify source Contents read and Repository creation or Administration write, destination policy and rate-limit evidence; inspect the exact destination before retrying",
    ).json_response(
        Method::POST,&[Literal("repos"),Literal(owner),Literal(repo),Literal("forks")],
        &[],Some(&payload),
    ).await
    }

    async fn submit_fork(
        &self,
        account: &ResolvedAccount,
        target: &ForkTarget,
    ) -> Result<ForkReply, HandError> {
        let (owner, repo) = target
            .source()
            .split_once('/')
            .ok_or(HandError::Configuration)?;
        let (http, kind) = self.fork_authority(account, target, owner, repo).await?;
        let response = Self::send_fork(&http, target, owner, repo, kind).await?;
        let result: ForkReply = decode(response.body)?;
        if response.status != 202 || !result.fork {
            return Err(HandError::InvalidResponse);
        }
        Ok(result)
    }
}

async fn repository_installation(
    jwt: &JsonHttp,
    owner: &str,
    repo: &str,
) -> Result<u64, HandError> {
    let response = jwt
        .json(
            Method::GET,
            &["repos", owner, repo, "installation"],
            &[],
            None,
        )
        .await?;
    installation_id(&response)
}
#[derive(Clone, Copy)]
enum OperationMode {
    Read,
    Write,
}

impl GitHub {
    async fn operation_client<D: AccountDirectory>(
        &self,
        directory: &D,
        selector: &str,
        repository: (&str, &str),
        mode: OperationMode,
    ) -> Result<(JsonHttp, bool), HandError> {
        let (owner, repo) = repository;
        let public_selector = briareus_git::read::public_selector(selector);
        let (http, public) = match mode {
            OperationMode::Read => self.read_client(directory, selector, owner, repo).await?,
            OperationMode::Write => (
                self.write_client(directory, selector, owner, repo).await?,
                false,
            ),
        };
        Ok((http, public && !public_selector))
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
        let result = self.submit_fork(&account, &target).await?;
        let acceptance = github_fork_acceptance(result.full_name, result.id, result.html_url);
        let fork = AcceptedFork::new(&target, &account.id, acceptance)?;
        Ok(ForkResult::GitHub {
            fork,
            private: result.private,
        })
    }
}

fn github_fork_acceptance(
    repository: String,
    id: u64,
    url: Option<String>,
) -> briareus_git::domain::ForkAcceptance {
    briareus_git::domain::ForkAcceptance {
        repository: repository,
        id: id,
        url: url,
        ready: false,
        message: "Fork accepted; verify destination and Git object readiness before checkout.",
    }
}

#[cfg(test)]
mod tests;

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
