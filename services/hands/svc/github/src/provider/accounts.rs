use super::{GitHub, app_jwt};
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
impl RateState {
    fn observe(&self, http: JsonHttp, id: &str, revision: &str, mode: &str) -> JsonHttp {
        let state = self.clone();
        let id = id.to_owned();
        let revision = revision.to_owned();
        let mode = mode.to_owned();
        http.with_observer(Arc::new(move|meta:HttpObservation|{
            if [meta.limit,meta.remaining,meta.used,meta.reset_epoch,meta.retry_after].into_iter().all(|x|x.is_none()){return;}
            let now=OffsetDateTime::now_utc();
            let reset=meta.reset_epoch.and_then(|n|OffsetDateTime::from_unix_timestamp(n).ok());
            let record=json!({"resource":meta.resource,"auth_mode":mode,"http_status":meta.status,
                "limit":meta.limit,"remaining":meta.remaining,"used":meta.used,"reset_epoch":meta.reset_epoch,
                "reset_at":reset.map(timestamp).unwrap_or_default(),
                "reset_in_seconds":meta.reset_epoch.map(|n|n.saturating_sub(now.unix_timestamp()).max(0)),
                 "retry_after_seconds":meta.retry_after,"request_id":meta.request_id,"observed_at":timestamp(now)});
            if let Ok(mut entries)=state.0.lock(){
                entries.retain(|(account,rev,_,_),_|account!=&id||rev==&revision);
                if entries.len()>=1024{entries.pop_first();}
                entries.insert((id.clone(),revision.clone(),mode.clone(),meta.resource),record);
            }
        }))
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
fn required_repo(repository: &str) -> Result<(&str, &str), HandError> {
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
            if !self.public_allow_anonymous_fallback {
                return Err(HandError::Invalid(
                    "GitHub public read-only access is disabled".into(),
                ));
            }
            let http = JsonHttp::anonymous(&self.origin, true, None, Self::headers())?
                .with_provider_scope("github");
            return Ok(PublicAccess {
                http: self
                    .rates
                    .observe(http, "public", "anonymous", "public_anonymous"),
                token: String::new(),
                reader: String::new(),
                revision: "anonymous".into(),
            });
        }
        let a = selected_account(directory, selector)
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        if a.auth_type != "github_token" {
            return Err(HandError::Invalid(
                "GITHUB_PUBLIC_READER_ACCOUNT must reference a github_token account".into(),
            ));
        }
        let revision = format!("{}:{}", a.id, a.updated_at);
        let reader = if a.alias.is_empty() {
            a.id.clone()
        } else {
            a.alias.clone()
        };
        Ok(PublicAccess {
            http: self.rates.observe(
                self.cached_client(&a, a.credential.trim())?,
                "public",
                &revision,
                "public_reader",
            ),
            token: a.credential.trim().to_owned(),
            reader,
            revision,
        })
    }
    async fn repository_access<D: AccountDirectory>(
        &self,
        directory: &D,
        account: Option<ResolvedAccount>,
        repository: &str,
    ) -> Result<RepoAccess, HandError> {
        let (owner, repo) = required_repo(repository)?;
        if let Some(a) = &account {
            match a.auth_type.as_str() {
                "github_token" => {
                    return Ok(RepoAccess {
                        http: self.scoped_client(a, "user_token", a.credential.trim())?,
                        account,
                        public: None,
                        installation_id: None,
                        permissions: Default::default(),
                        fallback: false,
                    });
                }
                "github_app" => {
                    let jwt = self.jwt_client(a)?;
                    match jwt
                        .json(
                            Method::GET,
                            &["repos", owner, repo, "installation"],
                            &[],
                            None,
                        )
                        .await
                    {
                        Ok(v) => {
                            let id = v["id"].as_u64().ok_or(HandError::InvalidResponse)?;
                            let token = self.installation_token(a, &jwt, id, false).await?;
                            let http = self.scoped_client(a, "installation", &token.token)?;
                            return Ok(RepoAccess {
                                http,
                                account,
                                public: None,
                                installation_id: Some(id),
                                permissions: token.permissions,
                                fallback: false,
                            });
                        }
                        Err(HandError::UpstreamStatus(404)) => {}
                        Err(e) => return Err(e),
                    }
                }
                _ => return Err(HandError::Forbidden),
            }
        }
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
        let (auth, app_id, identity, permissions) = if let Some(public) = &access.public {
            (
                "public",
                None,
                public.identity(),
                json!({"contents":"read","workflows":"none","pull_requests":"read","issues":"read","actions":"read","checks":"read"}),
            )
        } else {
            let a = access
                .account
                .as_ref()
                .ok_or(HandError::AccountUnavailable)?;
            let identity = self.identity(a, &access.http).await?;
            let permissions = if a.auth_type == "github_token" {
                let p = &repo["permissions"];
                let push = p["push"] == true || p["admin"] == true;
                json!({"repository_push":push,"repository_admin":p["admin"]==true,"repository_maintain":p["maintain"]==true,"contents":if push{"write"}else{"read"},
                    "workflows":"unknown","pull_requests":"unknown","issues":"unknown","actions":"unknown","checks":"unknown"})
            } else {
                let mut p = json!({});
                for name in [
                    "contents",
                    "workflows",
                    "pull_requests",
                    "issues",
                    "actions",
                    "checks",
                ] {
                    p[name] = json!(
                        access
                            .permissions
                            .get(name)
                            .and_then(Value::as_str)
                            .unwrap_or("none")
                    );
                }
                // These are installation-token observations, not the App's
                // configured ceiling. Missing or unexpected values are unknown.
                for name in ["repository_creation", "administration"] {
                    p[name] = json!(provisioning_permission(&access.permissions, name));
                }
                p
            };
            (
                a.auth_type.as_str(),
                a.external_id
                    .as_deref()
                    .filter(|_| a.auth_type == "github_app"),
                identity,
                permissions,
            )
        };
        let write = permissions["contents"] == "write";
        let mut r = json!({"repository":repository,"allowed_repository":true,"auth_type":auth,"app_id":app_id,"installation_id":access.installation_id,
            "agent_identity":identity,"repository_metadata":{"default_branch":string(&repo["default_branch"]),"fork":repo["fork"]==true,"archived":repo["archived"]==true},
            "permissions":permissions,"capabilities":{"branch_delete":write,"force_ref_update":write,"history_identity_rewrite":write},
            "bridge_policy":{"reserved_branches":self.protected_branches,"reserved_branch_mutation_allowed":false}});
        if access.fallback {
            r["access_mode"] = json!("public_read_fallback");
        }
        Ok(r)
    }
    async fn list_repos(
        &self,
        http: &JsonHttp,
        install: Option<u64>,
        public: bool,
    ) -> Result<Vec<Value>, HandError> {
        let mut repos = Vec::new();
        for page in 1..=1000 {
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
            let rows = rows.as_array().ok_or(HandError::InvalidResponse)?;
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
            AccountOperation::List => {
                accounts::list(
                    directory,
                    Provider::GitHub,
                    &self.public_reader_account,
                    self.public_allow_anonymous_fallback,
                )
                .await
            }
            AccountOperation::GitHubStatus(v) => {
                let repository = v.repository.trim();
                let account = selected_account(directory, &v.account_id).await?;
                let access = self
                    .repository_access(directory, account, repository)
                    .await?;
                let data = Self::repository_metadata(&access, repository).await?;
                let mut r = json!({"repository":data["full_name"].as_str().unwrap_or(repository),"default_branch":string(&data["default_branch"]),"private":data["private"]==true,"status":"ok"});
                if let Some(public) = &access.public {
                    r["auth_type"] = json!("public");
                    r["access_mode"] = json!(public.mode());
                    r["public_reader_account"] = json!(public.reader);
                    r["rate_limits"] = public.rate_status(&self.rates);
                    if access.fallback {
                        let a = access
                            .account
                            .as_ref()
                            .ok_or(HandError::AccountUnavailable)?;
                        r["auth_type"] = json!(a.auth_type);
                        r["selected_account_id"] = json!(a.id);
                        r["access_mode"] = json!("public_read_fallback");
                    }
                } else {
                    let a = access
                        .account
                        .as_ref()
                        .ok_or(HandError::AccountUnavailable)?;
                    r["auth_type"] = json!(a.auth_type);
                    r["access_mode"] = json!(if access.installation_id.is_some() {
                        "installation"
                    } else {
                        "user_token"
                    });
                    r["rate_limits"] = self.rate_status(a);
                    if let Some(id) = access.installation_id {
                        r["installation_id"] = json!(id);
                        r["app_id"] = json!(a.external_id);
                    }
                }
                let identity = if let Some(a) = &access.account {
                    if access.fallback {
                        let jwt = self.jwt_client(a)?;
                        let id = *self
                            .installations(&jwt)
                            .await?
                            .first()
                            .ok_or(HandError::AccountUnavailable)?;
                        let http = self.installation_client(a, &jwt, id).await?;
                        self.identity(a, &http).await?
                    } else {
                        self.identity(a, &access.http).await?
                    }
                } else {
                    access
                        .public
                        .as_ref()
                        .ok_or(HandError::AccountUnavailable)?
                        .identity()
                };
                r["app_identity"] = identity;
                Ok(r)
            }
            AccountOperation::GitHubCapabilities(v) => {
                let account = selected_account(directory, &v.account_id).await?;
                let mut r = match &account {
                    None => {
                        let public = self.public_transport(directory).await?;
                        json!({"account_id":"public","auth_type":"public","identity":{"login":"public","type":"Public"},"provider_permissions":{"contents":"read"},"provider_permissions_known":true,
                        "transport_auth":public.transport(),"reader_account":public.reader,"note":if public.reader.is_empty(){"Anonymous public GitHub access; read-only."}else{"Authenticated public GitHub access; read-only."}})
                    }
                    Some(a) if a.auth_type == "github_token" => {
                        let http = self.scoped_client(a, "user_token", a.credential.trim())?;
                        let data = http.json(Method::GET, &["user"], &[], None).await?;
                        if !data.is_object() {
                            return Err(HandError::InvalidResponse);
                        }
                        json!({"account_id":a.id,"auth_type":a.auth_type,"identity":{"login":string(&data["login"]),"name":string(&data["name"]),"type":string(&data["type"])},"provider_permissions":{},"provider_permissions_known":false,
                        "note":"GitHub user tokens do not expose one reliable account-global permission map; effective rights are repository/resource dependent."})
                    }
                    Some(a) if a.auth_type == "github_app" => {
                        let http = self.jwt_client(a)?;
                        let data = http.json(Method::GET, &["app"], &[], None).await?;
                        let permissions = data["permissions"]
                            .as_object()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(k, v)| (k, json!(string(&v))))
                            .collect::<serde_json::Map<_, _>>();
                        json!({"account_id":a.id,"auth_type":a.auth_type,"identity":{"app_id":a.external_id,"slug":string(&data["slug"]),"name":string(&data["name"])},"provider_permissions":permissions,"provider_permissions_known":true,
                        "note":"GitHub App permissions are the application ceiling; installation/repository selection can further reduce effective rights."})
                    }
                    _ => return Err(HandError::Forbidden),
                };
                let auth = account
                    .as_ref()
                    .map(|a| a.auth_type.as_str())
                    .unwrap_or("public");
                r["potential_capabilities"] = json!(accounts::potential(Provider::GitHub, auth));
                r["permission_scope"] = json!(accounts::scope(Provider::GitHub, account.is_none()));
                if !v.repository.trim().is_empty() {
                    let access = self
                        .repository_access(directory, account, v.repository.trim())
                        .await?;
                    r["repository"] = self.repo_capabilities(&access, v.repository.trim()).await?;
                }
                Ok(r)
            }
            AccountOperation::GitHubRepositories(v) => {
                let account = selected_account(directory, &v.account_id).await?;
                let mut repos = Vec::new();
                let mut app_id = None;
                let (auth, identity) = match &account {
                    None => {
                        let public = self.public_transport(directory).await?;
                        return Ok(json!({"auth_type":"public","count":0,"repositories":[],
                            "note":"Public selector addresses repositories explicitly by owner/name.",
                            "app_identity":public.identity()}));
                    }
                    Some(a) if a.auth_type == "github_token" => {
                        let http = self.scoped_client(a, "user_token", a.credential.trim())?;
                        repos = self.list_repos(&http, None, false).await?;
                        ("github_token", self.identity(a, &http).await?)
                    }
                    Some(a) if a.auth_type == "github_app" => {
                        let jwt = self.jwt_client(a)?;
                        let mut seen = BTreeSet::new();
                        let mut identity_http = None;
                        for id in self.installations(&jwt).await? {
                            let http = self.installation_client(a, &jwt, id).await?;
                            if identity_http.is_none() {
                                identity_http = Some(http.clone());
                            }
                            for item in self.list_repos(&http, Some(id), false).await? {
                                if seen.insert(string(&item["full_name"]).to_lowercase()) {
                                    repos.push(item);
                                }
                            }
                        }
                        app_id = a.external_id.clone();
                        (
                            "github_app",
                            self.identity(a, &identity_http.ok_or(HandError::AccountUnavailable)?)
                                .await?,
                        )
                    }
                    _ => return Err(HandError::Forbidden),
                };
                repos.sort_by_key(|r| string(&r["full_name"]).to_lowercase());
                let mut r = json!({"auth_type":auth,"count":repos.len(),"repositories":repos,"app_identity":identity});
                if let Some(id) = app_id {
                    r["app_id"] = json!(id);
                }
                Ok(r)
            }
            AccountOperation::GitHubRateLimits(v) => {
                let repository = v.repository.trim();
                let account = selected_account(directory, &v.account_id).await?;
                let (http, access_mode, reader, revision) = match &account {
                    None => {
                        let public = self.public_transport(directory).await?;
                        let mode = public.mode();
                        (public.http, mode, public.reader, public.revision)
                    }
                    Some(a) if a.auth_type == "github_token" => (
                        self.scoped_client(a, "user_token", a.credential.trim())?,
                        "user_token",
                        String::new(),
                        a.updated_at.clone(),
                    ),
                    Some(a) if a.auth_type == "github_app" => {
                        let jwt = self.jwt_client(a)?;
                        let id = if repository.is_empty() {
                            *self
                                .installations(&jwt)
                                .await?
                                .first()
                                .ok_or(HandError::AccountUnavailable)?
                        } else {
                            let (owner, repo) = required_repo(repository)?;
                            let data = jwt
                                .json(
                                    Method::GET,
                                    &["repos", owner, repo, "installation"],
                                    &[],
                                    None,
                                )
                                .await?;
                            data["id"].as_u64().ok_or(HandError::InvalidResponse)?
                        };
                        (
                            self.installation_client(a, &jwt, id).await?,
                            "installation",
                            String::new(),
                            a.updated_at.clone(),
                        )
                    }
                    _ => return Err(HandError::Forbidden),
                };
                let provider = http.json(Method::GET, &["rate_limit"], &[], None).await?;
                let id = account.as_ref().map(|a| a.id.as_str()).unwrap_or("public");
                let auth = account
                    .as_ref()
                    .map(|a| a.auth_type.as_str())
                    .unwrap_or("public");
                Ok(
                    json!({"account_id":id,"auth_type":auth,"access_mode":access_mode,"repository":repository,"public_reader_account":reader,"provider":provider,"observed":self.rates.entries(id,&revision)}),
                )
            }
            _ => Err(HandError::Configuration),
        }
    }
}
