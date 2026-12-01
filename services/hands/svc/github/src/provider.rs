use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

mod provision;
mod read;

use briareus_git::{
    application::SourceControlProvider,
    domain::{AcceptedFork, ForkResult, ForkTarget, Provider},
    provision::CreateOperation,
    read::{GITHUB_READS, ReadOperation},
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
}

impl Default for GitHub {
    fn default() -> Self {
        Self {
            origin: "https://api.github.com".into(),
            public_reader_account: String::new(),
            public_allow_anonymous_fallback: true,
            protected_branches: BTreeSet::new(),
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

#[derive(Deserialize)]
struct AccessToken {
    token: String,
    expires_at: String,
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
    }

    async fn installation_client(
        &self,
        jwt: &JsonHttp,
        installation_id: u64,
    ) -> Result<JsonHttp, HandError> {
        if installation_id == 0 {
            return Err(HandError::InvalidResponse);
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
        if token.token.is_empty() || token.expires_at.is_empty() {
            return Err(HandError::InvalidResponse);
        }
        self.client(&token.token)
    }

    async fn owner_installation(
        http: &JsonHttp,
        owner: &str,
        require_all: bool,
    ) -> Result<Installation, HandError> {
        for route in ["users", "orgs"] {
            match http
                .json(Method::GET, &[route, owner, "installation"], &[], None)
                .await
            {
                Err(HandError::UpstreamStatus(404)) => continue,
                result => return decode::<Installation>(result?)?.validate(owner, require_all),
            }
        }
        Err(HandError::AccountUnavailable)
    }

    async fn user_authority(
        &self,
        account: &ResolvedAccount,
        owner: &str,
    ) -> Result<(JsonHttp, OwnerKind), HandError> {
        let http = self.client(account.credential.trim())?;
        let user: Identity = decode(http.json(Method::GET, &["user"], &[], None).await?)?;
        if user.login.is_empty() || user.kind != OwnerKind::User {
            return Err(HandError::InvalidResponse);
        }
        let kind = if user.login.eq_ignore_ascii_case(owner) {
            OwnerKind::User
        } else {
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
                let jwt = self.client(&app_jwt(account)?)?;
                let source = decode::<Installation>(
                    jwt.json(
                        Method::GET,
                        &["repos", owner, repository, "installation"],
                        &[],
                        None,
                    )
                    .await?,
                )?
                .validate(owner, false)?;
                let destination = Self::owner_installation(&jwt, target.namespace(), true).await?;
                if destination.account.kind == OwnerKind::User && source.id != destination.id {
                    return Err(HandError::Invalid(
                        "fork into a different personal installation requires a user token for that destination".into(),
                    ));
                }
                Ok((
                    self.installation_client(&jwt, source.id).await?,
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
                    (StatusCode::FORBIDDEN,Json(json!({"message":"Resource not accessible by integration"})))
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
        assert!(matches!(
            provider.fork(account.clone(), target).await,
            Err(HandError::Forbidden)
        ));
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
