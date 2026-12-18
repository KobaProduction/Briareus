use crate::domain::Provider;
use briareus_hand_core::{AccountDirectory, HandError};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selected {
    pub account_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub account_id: String,
    #[serde(default)]
    pub repository: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusInput {
    pub account_id: String,
    pub repository: String,
}
pub enum AccountOperation {
    GitHubCapabilities(Capabilities),
    GitHubStatus(StatusInput),
    GitHubRateLimits(Capabilities),
    GitHubRepositories(Selected),
    List,
    GitLabStatus(Selected),
    GitLabCapabilities(Capabilities),
}
impl AccountOperation {
    pub fn tools(provider: Provider) -> &'static [&'static str] {
        match provider {
            Provider::GitHub => &[
                "accounts",
                "account_capabilities",
                "status",
                "rate_limits",
                "list_repositories",
            ],
            Provider::GitLab => &["accounts", "account_status", "account_capabilities"],
        }
    }
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        if name == "accounts" {
            let _: Empty = parse_args(args)?;
            return Ok(Self::List);
        }
        match provider {
            Provider::GitHub => Self::parse_github(name, args),
            Provider::GitLab => Self::parse_gitlab(name, args),
        }
    }

    fn parse_github(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "account_capabilities" => parse_args(args).map(Self::GitHubCapabilities),
            "status" => parse_args(args).map(Self::GitHubStatus),
            "rate_limits" => parse_args(args).map(Self::GitHubRateLimits),
            "list_repositories" => parse_args(args).map(Self::GitHubRepositories),
            _ => Err(unknown_operation()),
        }
    }

    fn parse_gitlab(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "account_status" => parse_args(args).map(Self::GitLabStatus),
            "account_capabilities" => parse_args(args).map(Self::GitLabCapabilities),
            _ => Err(unknown_operation()),
        }
    }
}

fn unknown_operation() -> HandError {
    HandError::Invalid("unknown account operation".into())
}

fn parse_args<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
    serde_json::from_value(args).map_err(|_| HandError::Invalid("invalid account arguments".into()))
}

pub fn potential(provider: Provider, auth: &str) -> Vec<&'static str> {
    match provider {
        Provider::GitHub => github_potential(auth),
        Provider::GitLab => gitlab_potential(auth),
    }
}

const GITHUB_PUBLIC: &[&str] = &[
    "repository_read",
    "issues",
    "pull_requests",
    "actions",
    "checks",
    "git_history",
];
const GITHUB_AUTHENTICATED: &[&str] = &[
    "repository_read",
    "repository_write",
    "issues",
    "pull_requests",
    "reviews",
    "actions",
    "checks",
    "git_history",
];
const GITLAB_JOB: &[&str] = &[
    "job_status",
    "repository_branches",
    "repository_tags",
    "repository_checkout",
    "merge_request_read",
    "merge_request_notes_read",
    "job_artifacts",
    "job_token_scoped_access",
];
const GITLAB_AUTHENTICATED: &[&str] = &[
    "project_read",
    "repository_read",
    "repository_write",
    "issues",
    "merge_requests",
    "reviews",
    "checks",
    "repository_tags",
    "job_artifacts",
    "pipelines",
];

fn github_potential(auth: &str) -> Vec<&'static str> {
    match auth {
        "public" => GITHUB_PUBLIC.to_vec(),
        "github_app" => with_scope(GITHUB_AUTHENTICATED, "installation_scoped_access"),
        _ => with_scope(GITHUB_AUTHENTICATED, "user_token_scoped_access"),
    }
}

fn gitlab_potential(auth: &str) -> Vec<&'static str> {
    match auth {
        "public" => vec!["project_read", "repository_read"],
        "job_token" => GITLAB_JOB.to_vec(),
        "private_token" => with_scope(GITLAB_AUTHENTICATED, "personal_access_token_scoped_access"),
        _ => with_scope(GITLAB_AUTHENTICATED, "oauth_bearer_scoped_access"),
    }
}

fn with_scope(values: &[&'static str], scope: &'static str) -> Vec<&'static str> {
    let mut values = values.to_vec();
    values.push(scope);
    values
}

pub fn scope(provider: Provider, public: bool) -> &'static str {
    match (provider, public) {
        (Provider::GitHub, true) => "public-repositories-only",
        (Provider::GitHub, false) => "repository-dependent",
        (Provider::GitLab, true) => "public-projects-only",
        (Provider::GitLab, false) => "project-dependent",
    }
}
// Legacy Panel-backed directories return `sources`; the owner-local account
// store introduced during #594 currently returns `accounts`. Accept either
// exact schema, but never silently choose when both are supplied.
fn directory_rows(value: &Value) -> Result<&Vec<Value>, HandError> {
    let object = value.as_object().ok_or(HandError::InvalidResponse)?;
    match (object.get("sources"), object.get("accounts")) {
        (Some(Value::Array(rows)), None) | (None, Some(Value::Array(rows))) => Ok(rows),
        _ => Err(HandError::InvalidResponse),
    }
}

pub async fn list<D: AccountDirectory>(
    directory: &D,
    provider: Provider,
    reader: &str,
    anonymous: bool,
) -> Result<Value, HandError> {
    let sources = directory.sources().await?;
    let reader = PublicReader {
        alias: reader,
        anonymous,
    };
    let mut accounts = Vec::new();
    for row in directory_rows(&sources)? {
        if let Some(item) = project_account(row, provider, &reader)? {
            accounts.push(item);
        }
    }
    accounts.push(public_account(provider, &reader));
    Ok(json!({"count":accounts.len(),"accounts":accounts}))
}

struct PublicReader<'a> {
    alias: &'a str,
    anonymous: bool,
}

impl PublicReader<'_> {
    fn has_fallback(&self) -> bool {
        !self.alias.is_empty() || self.anonymous
    }

    fn selector(&self) -> &str {
        if self.alias.is_empty() {
            "none"
        } else {
            self.alias
        }
    }

    fn transport(&self) -> &'static str {
        if !self.alias.is_empty() {
            "authenticated_reader"
        } else if self.anonymous {
            "anonymous"
        } else {
            "unavailable"
        }
    }
}

fn project_account(
    row: &Value,
    provider: Provider,
    reader: &PublicReader<'_>,
) -> Result<Option<Value>, HandError> {
    let auth = row["auth_type"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    let alias = row["alias"].as_str().ok_or(HandError::InvalidResponse)?;
    if legacy_reader(provider, auth, alias) {
        return Ok(None);
    }
    let mut item = copy_public_fields(row);
    item["potential_capabilities"] = json!(potential(provider, auth));
    item["permission_scope"] = json!(account_scope(provider, auth));
    item["preferred_selector"] = json!(alias);
    item["selector_stability"] = json!("stable_alias");
    if provider == Provider::GitHub && auth == "github_app" {
        item["public_read_fallback"] = json!(reader.has_fallback());
    }
    Ok(Some(item))
}

fn legacy_reader(provider: Provider, auth: &str, alias: &str) -> bool {
    provider == Provider::GitHub
        && auth == "github_token"
        && alias.eq_ignore_ascii_case("authenticated")
}

fn account_scope(provider: Provider, auth: &str) -> &'static str {
    if provider == Provider::GitLab && auth == "job_token" {
        "ci-job-endpoint-dependent"
    } else {
        scope(provider, false)
    }
}

// Explicit projection protects against unexpected secret fields from any directory.
const PUBLIC_FIELDS: &[&str] = &[
    "id",
    "alias",
    "provider",
    "auth_type",
    "base_url",
    "external_id",
    "verify_tls",
    "ca_cert_pem",
    "enabled",
    "created_at",
    "updated_at",
];

fn copy_public_fields(row: &Value) -> Value {
    let mut item = json!({});
    for &key in PUBLIC_FIELDS {
        if let Some(value) = row.get(key) {
            item[key] = value.clone();
        }
    }
    item
}

fn public_account(provider: Provider, reader: &PublicReader<'_>) -> Value {
    let mut public = json!({"id":"public","alias":"public","provider":provider.id(),"auth_type":"public",
        "base_url":if provider==Provider::GitHub{"https://api.github.com"}else{"https://gitlab.com"},
        "external_id":null,"verify_tls":true,"ca_cert_pem":null,"enabled":true,"created_at":"","updated_at":"",
        "potential_capabilities":if provider==Provider::GitHub{vec!["repository_read","git_history"]}else{potential(provider,"public")},
        "permission_scope":scope(provider,true),"preferred_selector":"public","selector_stability":"stable_alias"});
    if provider == Provider::GitHub {
        public["transport_auth"] = json!(reader.transport());
        public["reader_selector"] = json!(reader.selector());
        public["anonymous_fallback"] = json!(reader.anonymous);
    }
    public
}

#[cfg(test)]
mod tests {
    use super::*;
    use briareus_hand_core::ResolvedAccount;

    struct Directory(Value);
    impl AccountDirectory for Directory {
        fn provider(&self) -> &str {
            "github"
        }
        async fn sources(&self) -> Result<Value, HandError> {
            Ok(self.0.clone())
        }
        async fn resolve(&self, _: &str) -> Result<ResolvedAccount, HandError> {
            Err(HandError::AccountUnavailable)
        }
    }

    #[tokio::test]
    async fn legacy_and_owner_local_directory_shapes_have_equal_safe_public_output() {
        let owner = json!({
            "id":"example-id", "alias":"example", "provider":"github", "auth_type":"github_app",
            "base_url":"https://api.github.com", "enabled":true,
            "credential":"must-not-leak", "encrypted":"must-not-leak"
        });
        let original = github_directory(json!({"sources":[owner.clone()],"count":1})).await;
        let migrated = github_directory(json!({"accounts":[owner],"count":1})).await;
        assert_eq!(original, migrated);
        assert_safe_public_projection(&migrated);
    }

    async fn github_directory(payload: Value) -> Value {
        list(&Directory(payload), Provider::GitHub, "", true)
            .await
            .unwrap()
    }

    fn assert_safe_public_projection(migrated: &Value) {
        assert_eq!(migrated["count"], 2); // selected App + explicit public reader
        assert_eq!(migrated["accounts"][0]["preferred_selector"], "example");
        assert_eq!(migrated["accounts"][0]["auth_type"], "github_app");
        assert_eq!(migrated["accounts"][1]["id"], "public");
        assert!(!migrated.to_string().contains("must-not-leak"));
    }

    #[tokio::test]
    async fn job_account_scope_is_distinct_from_public_project_reads() {
        let directory = Directory(json!({"accounts":[{
            "id":"example-job", "alias":"job", "provider":"gitlab", "auth_type":"job_token"
        }]}));
        let projected = list(&directory, Provider::GitLab, "", true).await.unwrap();
        assert_eq!(
            projected["accounts"][0]["permission_scope"],
            "ci-job-endpoint-dependent"
        );
        assert_eq!(
            projected["accounts"][1]["permission_scope"],
            "public-projects-only"
        );
        assert_eq!(
            projected["accounts"][1]["potential_capabilities"],
            json!(["project_read", "repository_read"])
        );
    }

    #[tokio::test]
    async fn ambiguous_or_malformed_directory_schema_fails_closed() {
        for payload in [
            json!({}),
            json!({"sources":null}),
            json!({"accounts":{}}),
            json!({"sources":[],"accounts":[]}),
            json!({"sources":[],"accounts":null}),
            json!({"sources":[{"auth_type":"github_app"}]}),
            json!({"accounts":[{"alias":"example"}]}),
        ] {
            assert!(matches!(
                list(&Directory(payload), Provider::GitHub, "", true).await,
                Err(HandError::InvalidResponse)
            ));
        }
    }
}
