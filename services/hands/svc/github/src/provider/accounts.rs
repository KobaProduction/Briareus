use super::{GitHub, app_jwt};
mod operations;
use briareus_git::{
    accounts::{self, AccountOperation},
    domain::Provider,
    read::selected_account,
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ResolvedAccount, http::HttpObservation,
};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type RateKey = (String, String, String, String);
#[derive(Default, Clone)]
pub(super) struct RateState(Arc<Mutex<BTreeMap<RateKey, Value>>>);
fn timestamp(t: OffsetDateTime) -> String {
    t.format(&Rfc3339)
        .unwrap_or_default()
        .replace('Z', "+00:00")
}

struct RateScope {
    id: String,
    revision: String,
    mode: String,
}

struct RateObserver {
    state: RateState,
    scope: RateScope,
}

fn observed_rate(meta: &HttpObservation, mode: &str, now: OffsetDateTime) -> Value {
    let reset = meta
        .reset_epoch
        .and_then(|epoch| OffsetDateTime::from_unix_timestamp(epoch).ok());
    json!({"resource":meta.resource,"auth_mode":mode,"http_status":meta.status,
        "limit":meta.limit,"remaining":meta.remaining,"used":meta.used,
        "reset_epoch":meta.reset_epoch,"reset_at":reset.map(timestamp).unwrap_or_default(),
        "reset_in_seconds":meta.reset_epoch
            .map(|epoch|epoch.saturating_sub(now.unix_timestamp()).max(0)),
        "retry_after_seconds":meta.retry_after,"request_id":meta.request_id,
        "observed_at":timestamp(now)})
}

impl RateObserver {
    fn record_rate(&self, resource: String, record: Value) {
        if let Ok(mut entries) = self.state.0.lock() {
            entries.retain(|(account, revision, _, _), _| {
                account != &self.scope.id || revision == &self.scope.revision
            });
            if entries.len() >= 1024 {
                entries.pop_first();
            }
            entries.insert(
                (
                    self.scope.id.clone(),
                    self.scope.revision.clone(),
                    self.scope.mode.clone(),
                    resource,
                ),
                record,
            );
        }
    }

    fn record(&self, meta: HttpObservation) {
        let any_rate_data = [
            meta.limit,
            meta.remaining,
            meta.used,
            meta.reset_epoch,
            meta.retry_after,
        ]
        .into_iter()
        .any(|value| value.is_some());
        if !any_rate_data {
            return;
        }
        let record = observed_rate(&meta, &self.scope.mode, OffsetDateTime::now_utc());
        self.record_rate(meta.resource, record);
    }
}
impl RateState {
    fn observe(&self, http: JsonHttp, id: &str, revision: &str, mode: &str) -> JsonHttp {
        let observer = RateObserver {
            state: self.clone(),
            scope: RateScope {
                id: id.into(),
                revision: revision.into(),
                mode: mode.into(),
            },
        };
        http.with_observer(Arc::new(move |meta| observer.record(meta)))
    }
    fn entries(&self, id: &str, revision: &str) -> Vec<Value> {
        self.0
            .lock()
            .map(|map| {
                map.iter()
                    .filter(|((account, rev, _, _), _)| account == id && rev == revision)
                    .map(|(_, v)| v.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}
pub(super) struct PublicAccess {
    pub http: JsonHttp,
    pub(super) token: String,
    reader: String,
    revision: String,
}
impl PublicAccess {
    fn mode(&self) -> &'static str {
        if self.reader.is_empty() {
            "public_anonymous"
        } else {
            "public_authenticated"
        }
    }
    fn transport(&self) -> &'static str {
        if self.reader.is_empty() {
            "anonymous"
        } else {
            "authenticated_reader"
        }
    }
    fn rate_status(&self, rates: &RateState) -> Value {
        json!({"auth_type":"public","public_only":true,"public_reader_account":self.reader,"entries":rates.entries("public",&self.revision)})
    }
    fn identity(&self) -> Value {
        json!({"source":if self.reader.is_empty(){"public_anonymous"}else{"public_authenticated_reader"},"display_name":"public","login":"public","id":0,"type":"Public","name":"public","email":"","reader_account":self.reader,"transport_authenticated":!self.reader.is_empty()})
    }
}
struct RepoAccess {
    http: JsonHttp,
    account: Option<ResolvedAccount>,
    public: Option<PublicAccess>,
    installation_id: Option<u64>,
    permissions: serde_json::Map<String, Value>,
    fallback: bool,
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn provisioning_permission(
    permissions: &serde_json::Map<String, Value>,
    name: &str,
) -> &'static str {
    match permissions.get(name).and_then(Value::as_str) {
        Some("write") => "write",
        Some("read") => "read",
        Some("none") => "none",
        _ => "unknown",
    }
}
pub(super) fn required_repo(repository: &str) -> Result<(&str, &str), HandError> {
    repository
        .split_once('/')
        .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'))
        .ok_or_else(|| HandError::Invalid("repository must be owner/name".into()))
}
fn project_repo(item: &Value, install: Option<u64>, public: bool) -> Value {
    let mut r = json!({"full_name":string(&item["full_name"]),"private":item["private"].as_bool().unwrap_or(false),
        "default_branch":string(&item["default_branch"]),"archived":item["archived"].as_bool().unwrap_or(false),"fork":item["fork"].as_bool().unwrap_or(false),
        "permissions":if public{json!({"pull":true,"push":false,"admin":false,"maintain":false})}else{item["permissions"].as_object().cloned().map(Value::Object).unwrap_or_else(||json!({}))}});
    if let Some(id) = install {
        r["installation_id"] = json!(id);
    }
    r
}

struct CapabilityDetails {
    auth: String,
    app_id: Option<String>,
    identity: Value,
    permissions: Value,
}

fn user_repo_permissions(repo: &Value) -> Value {
    let rights = &repo["permissions"];
    let push = rights["push"] == true || rights["admin"] == true;
    json!({"repository_push":push,"repository_admin":rights["admin"]==true,
        "repository_maintain":rights["maintain"]==true,
        "contents":if push{"write"}else{"read"},
        "workflows":"unknown","pull_requests":"unknown","issues":"unknown",
        "actions":"unknown","checks":"unknown"})
}

const STANDARD_GITHUB_PERMISSIONS: &[&str] = &[
    "contents",
    "workflows",
    "pull_requests",
    "issues",
    "actions",
    "checks",
];

fn app_repo_permissions(access: &RepoAccess) -> Value {
    let mut permissions = json!({});
    for name in STANDARD_GITHUB_PERMISSIONS {
        permissions[*name] = json!(
            access
                .permissions
                .get(*name)
                .and_then(Value::as_str)
                .unwrap_or("none")
        );
    }
    for name in ["repository_creation", "administration"] {
        permissions[name] = json!(provisioning_permission(&access.permissions, name));
    }
    permissions
}

async fn fetch_repo_page(
    http: &JsonHttp,
    install: Option<u64>,
    page: usize,
) -> Result<Vec<Value>, HandError> {
    let number = page.to_string();
    let mut query = vec![("per_page", "100"), ("page", number.as_str())];
    let path = if install.is_some() {
        ["installation", "repositories"]
    } else {
        query.push(("affiliation", "owner,collaborator,organization_member"));
        ["user", "repos"]
    };
    let data = http.json(Method::GET, &path, &query, None).await?;
    let rows = if install.is_some() {
        &data["repositories"]
    } else {
        &data
    };
    Ok(rows.as_array().ok_or(HandError::InvalidResponse)?.clone())
}

fn append_repositories(
    repos: &mut Vec<Value>,
    rows: &[Value],
    install: Option<u64>,
    public: bool,
) -> Result<(), HandError> {
    for item in rows {
        if !item.is_object() {
            return Err(HandError::InvalidResponse);
        }
        if string(&item["full_name"]).is_empty()
            || (public && item["private"].as_bool() != Some(false))
        {
            continue;
        }
        repos.push(project_repo(item, install, public));
    }
    Ok(())
}

impl GitHub {
    fn selected_public_access(&self, account: &ResolvedAccount) -> Result<PublicAccess, HandError> {
        let revision = format!("{}:{}", account.id, account.updated_at);
        let reader = if account.alias.is_empty() {
            account.id.clone()
        } else {
            account.alias.clone()
        };
        let http = self.cached_client(account, account.credential.trim())?;
        Ok(PublicAccess {
            http: self
                .rates
                .observe(http, "public", &revision, "public_reader"),
            token: account.credential.trim().to_owned(),
            reader,
            revision,
        })
    }

    fn installation_access(
        &self,
        account: &ResolvedAccount,
        id: u64,
        token: super::AccessToken,
    ) -> Result<RepoAccess, HandError> {
        Ok(RepoAccess {
            http: self.scoped_client(account, "installation", &token.token)?,
            account: Some(account.clone()),
            public: None,
            installation_id: Some(id),
            permissions: token.permissions,
            fallback: false,
        })
    }

    async fn account_list<D: AccountDirectory>(&self, directory: &D) -> Result<Value, HandError> {
        accounts::list(
            directory,
            Provider::GitHub,
            &self.public_reader_account,
            self.public_allow_anonymous_fallback,
        )
        .await
    }
}
impl GitHub {
    fn anonymous_transport(&self) -> Result<PublicAccess, HandError> {
        if !self.public_allow_anonymous_fallback {
            return Err(HandError::Invalid(
                "GitHub public read-only access is disabled".into(),
            ));
        }
        let http = JsonHttp::anonymous(&self.origin, true, None, Self::headers())?
            .with_provider_scope("github");
        Ok(PublicAccess {
            http: self
                .rates
                .observe(http, "public", "anonymous", "public_anonymous"),
            token: String::new(),
            reader: String::new(),
            revision: "anonymous".into(),
        })
    }

    async fn reader_transport<D: AccountDirectory>(
        &self,
        directory: &D,
        selector: &str,
    ) -> Result<PublicAccess, HandError> {
        let account = selected_account(directory, selector)
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        if account.auth_type != "github_token" {
            return Err(HandError::Invalid(
                "GITHUB_PUBLIC_READER_ACCOUNT must reference a github_token account".into(),
            ));
        }
        self.selected_public_access(&account)
    }
}
impl GitHub {
    fn token_repository_access(&self, account: ResolvedAccount) -> Result<RepoAccess, HandError> {
        let http = self.scoped_client(&account, "user_token", account.credential.trim())?;
        Ok(RepoAccess {
            http,
            account: Some(account),
            public: None,
            installation_id: None,
            permissions: Default::default(),
            fallback: false,
        })
    }

    async fn app_repository_access(
        &self,
        account: &ResolvedAccount,
        owner: &str,
        repo: &str,
    ) -> Result<Option<RepoAccess>, HandError> {
        let jwt = self.jwt_client(account)?;
        let id = match super::repository_installation(&jwt, owner, repo).await {
            Ok(id) => id,
            Err(HandError::UpstreamStatus(404)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let token = self.installation_token(account, &jwt, id, false).await?;
        Ok(Some(self.installation_access(account, id, token)?))
    }

    async fn public_repository_access<D: AccountDirectory>(
        &self,
        directory: &D,
        account: Option<ResolvedAccount>,
    ) -> Result<RepoAccess, HandError> {
        let access = self.public_transport(directory).await?;
        let fallback = account.is_some();
        Ok(RepoAccess {
            http: access.http.clone(),
            account,
            public: Some(access),
            installation_id: None,
            permissions: Default::default(),
            fallback,
        })
    }
}
fn public_capability_details(public: &PublicAccess) -> CapabilityDetails {
    CapabilityDetails {
        auth: "public".into(),
        app_id: None,
        identity: public.identity(),
        permissions: json!({"contents":"read","workflows":"none",
            "pull_requests":"read","issues":"read",
            "actions":"read","checks":"read"}),
    }
}

impl GitHub {
    async fn account_capability_details(
        &self,
        access: &RepoAccess,
        repo: &Value,
    ) -> Result<CapabilityDetails, HandError> {
        let account = access
            .account
            .as_ref()
            .ok_or(HandError::AccountUnavailable)?;
        Ok(CapabilityDetails {
            auth: account.auth_type.clone(),
            app_id: account
                .external_id
                .clone()
                .filter(|_| account.auth_type == "github_app"),
            identity: self.identity(account, &access.http).await?,
            permissions: if account.auth_type == "github_token" {
                user_repo_permissions(repo)
            } else {
                app_repo_permissions(access)
            },
        })
    }

    async fn capability_details(
        &self,
        access: &RepoAccess,
        repo: &Value,
    ) -> Result<CapabilityDetails, HandError> {
        if let Some(public) = &access.public {
            Ok(public_capability_details(public))
        } else {
            self.account_capability_details(access, repo).await
        }
    }

    fn capability_report(
        &self,
        access: &RepoAccess,
        repo: &Value,
        repository: &str,
        details: CapabilityDetails,
    ) -> Value {
        let write = details.permissions["contents"] == "write";
        let mut result = json!({"repository":repository,"allowed_repository":true,
            "auth_type":details.auth,"app_id":details.app_id,
            "installation_id":access.installation_id,
            "agent_identity":details.identity,
            "repository_metadata":{"default_branch":string(&repo["default_branch"]),
                "fork":repo["fork"]==true,"archived":repo["archived"]==true},
            "permissions":details.permissions,"capabilities":{"branch_delete":write,
                "force_ref_update":write,"history_identity_rewrite":write},
            "bridge_policy":{"reserved_branches":self.protected_branches,
                "reserved_branch_mutation_allowed":false}});
        if access.fallback {
            result["access_mode"] = json!("public_read_fallback");
        }
        result
    }
}
impl GitHub {
    fn cached_client(&self, a: &ResolvedAccount, token: &str) -> Result<JsonHttp, HandError> {
        let pool = self
            .http_cache
            .get_or_create_with(a, "github-api", || self.client(token))?;
        (*pool)
            .clone()
            .with_auth("Authorization", &format!("Bearer {token}"))
    }

    pub(super) fn scoped_client(
        &self,
        a: &ResolvedAccount,
        mode: &str,
        token: &str,
    ) -> Result<JsonHttp, HandError> {
        Ok(self
            .rates
            .observe(self.cached_client(a, token)?, &a.id, &a.updated_at, mode))
    }
    pub(super) fn jwt_client(&self, a: &ResolvedAccount) -> Result<JsonHttp, HandError> {
        self.scoped_client(a, "github_app_jwt", &app_jwt(a)?)
    }
    pub(super) async fn public_transport<D: AccountDirectory>(
        &self,
        directory: &D,
    ) -> Result<PublicAccess, HandError> {
        let selector = self.public_reader_account.trim();
        if selector.is_empty() {
            self.anonymous_transport()
        } else {
            self.reader_transport(directory, selector).await
        }
    }
    async fn repository_access<D: AccountDirectory>(
        &self,
        directory: &D,
        account: Option<ResolvedAccount>,
        repository: &str,
    ) -> Result<RepoAccess, HandError> {
        let (owner, repo) = required_repo(repository)?;
        let Some(account) = account else {
            return self.public_repository_access(directory, None).await;
        };
        match account.auth_type.clone().as_str() {
            "github_token" => self.token_repository_access(account),
            "github_app" => {
                if let Some(access) = self.app_repository_access(&account, owner, repo).await? {
                    return Ok(access);
                }
                self.public_repository_access(directory, Some(account))
                    .await
            }
            _ => Err(HandError::Forbidden),
        }
    }
    async fn repository_metadata(
        access: &RepoAccess,
        repository: &str,
    ) -> Result<Value, HandError> {
        let (owner, repo) = required_repo(repository)?;
        let data = access
            .http
            .json(Method::GET, &["repos", owner, repo], &[], None)
            .await
            .map_err(HandError::resource_rejection)?;
        if !data.is_object() {
            return Err(HandError::InvalidResponse);
        }
        if access.public.is_some() && data["private"].as_bool() != Some(false) {
            return Err(HandError::Forbidden);
        }
        Ok(data)
    }
    fn rate_status(&self, a: &ResolvedAccount) -> Value {
        json!({"auth_type":a.auth_type,"public_only":false,"public_reader_account":"","entries":self.rates.entries(&a.id,&a.updated_at)})
    }
    async fn repo_capabilities(
        &self,
        access: &RepoAccess,
        repository: &str,
    ) -> Result<Value, HandError> {
        let repo = Self::repository_metadata(access, repository).await?;
        let details = self.capability_details(access, &repo).await?;
        Ok(self.capability_report(access, &repo, repository, details))
    }
    async fn list_repos(
        &self,
        http: &JsonHttp,
        install: Option<u64>,
        public: bool,
    ) -> Result<Vec<Value>, HandError> {
        let mut repos = Vec::new();
        for page in 1..=1000 {
            let rows = fetch_repo_page(http, install, page).await?;
            append_repositories(&mut repos, &rows, install, public)?;
            if rows.len() < 100 {
                return Ok(repos);
            }
        }
        Err(HandError::Invalid(
            "repository pagination limit exceeded".into(),
        ))
    }
    pub(super) async fn account_operation<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: AccountOperation,
    ) -> Result<Value, HandError> {
        match operation {
            AccountOperation::List => self.account_list(directory).await,
            AccountOperation::GitHubStatus(v) => self.account_status(directory, v).await,
            AccountOperation::GitHubCapabilities(v) => {
                self.account_capabilities(directory, v).await
            }
            AccountOperation::GitHubRepositories(v) => {
                self.account_repositories(directory, v).await
            }
            AccountOperation::GitHubRateLimits(v) => self.account_rate_limits(directory, v).await,
            _ => Err(HandError::Configuration),
        }
    }
}

#[cfg(test)]
mod account_contracts {
    use super::*;

    #[test]
    fn app_permissions_keep_unknown_grants_unknown() {
        let access = RepoAccess {
            http: JsonHttp::anonymous("https://api.github.com", true, None, GitHub::headers())
                .unwrap(),
            account: None,
            public: None,
            installation_id: None,
            permissions: Default::default(),
            fallback: false,
        };
        let perms = app_repo_permissions(&access);
        assert_eq!(perms["contents"], "none");
        assert_eq!(perms["repository_creation"], "unknown");
    }

    #[test]
    fn token_permission_projection_tracks_actual_push_rights() {
        let perms = user_repo_permissions(&json!({"permissions":{"pull":true}}));
        assert_eq!(perms["contents"], "read");
        assert_eq!(perms["repository_push"], false);
        let perms = user_repo_permissions(&json!({"permissions":{"push":true}}));
        assert_eq!(perms["contents"], "write");
    }
}
