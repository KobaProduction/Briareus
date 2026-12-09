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
        fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, HandError> {
            serde_json::from_value(v)
                .map_err(|_| HandError::Invalid("invalid account arguments".into()))
        }
        match (provider, name) {
            (_, "accounts") => {
                let _: Empty = parse(args)?;
                Ok(Self::List)
            }
            (Provider::GitHub, "account_capabilities") => {
                Ok(Self::GitHubCapabilities(parse(args)?))
            }
            (Provider::GitHub, "status") => Ok(Self::GitHubStatus(parse(args)?)),
            (Provider::GitHub, "rate_limits") => Ok(Self::GitHubRateLimits(parse(args)?)),
            (Provider::GitHub, "list_repositories") => Ok(Self::GitHubRepositories(parse(args)?)),
            (Provider::GitLab, "account_status") => Ok(Self::GitLabStatus(parse(args)?)),
            (Provider::GitLab, "account_capabilities") => {
                Ok(Self::GitLabCapabilities(parse(args)?))
            }
            _ => Err(HandError::Invalid("unknown account operation".into())),
        }
    }
}
pub fn potential(provider: Provider, auth: &str) -> Vec<&'static str> {
    match (provider, auth) {
        (Provider::GitHub, "public") => vec![
            "repository_read",
            "issues",
            "pull_requests",
            "actions",
            "checks",
            "git_history",
        ],
        (Provider::GitHub, _) => {
            let mut v = vec![
                "repository_read",
                "repository_write",
                "issues",
                "pull_requests",
                "reviews",
                "actions",
                "checks",
                "git_history",
            ];
            v.push(if auth == "github_app" {
                "installation_scoped_access"
            } else {
                "user_token_scoped_access"
            });
            v
        }
        (Provider::GitLab, "public") => vec!["project_read", "repository_read"],
        (Provider::GitLab, "job_token") => vec![
            "job_status",
            "repository_branches",
            "repository_tags",
            "repository_checkout",
            "merge_request_read",
            "merge_request_notes_read",
            "job_artifacts",
            "job_token_scoped_access",
        ],
        (Provider::GitLab, _) => {
            let mut v = vec![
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
            v.push(match auth {
                "private_token" => "personal_access_token_scoped_access",
                _ => "oauth_bearer_scoped_access",
            });
            v
        }
    }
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
    let rows = directory_rows(&sources)?;
    let mut accounts = Vec::new();
    for row in rows {
        let auth = row["auth_type"]
            .as_str()
            .ok_or(HandError::InvalidResponse)?;
        let alias = row["alias"].as_str().ok_or(HandError::InvalidResponse)?;
        if provider == Provider::GitHub
            && auth == "github_token"
            && alias.eq_ignore_ascii_case("authenticated")
        {
            continue;
        }
        // Explicit projection protects against unexpected secret fields from any directory.
        let mut item = json!({});
        for key in [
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
        ] {
            if let Some(value) = row.get(key) {
                item[key] = value.clone();
            }
        }
        item["potential_capabilities"] = json!(potential(provider, auth));
        item["permission_scope"] = json!(if provider == Provider::GitLab && auth == "job_token" {
            "ci-job-endpoint-dependent"
        } else {
            scope(provider, false)
        });
        item["preferred_selector"] = json!(alias);
        item["selector_stability"] = json!("stable_alias");
        if provider == Provider::GitHub && auth == "github_app" {
            item["public_read_fallback"] = json!(!reader.is_empty() || anonymous);
        }
        accounts.push(item);
    }
    let mut public = json!({"id":"public","alias":"public","provider":provider.id(),"auth_type":"public",
        "base_url":if provider==Provider::GitHub{"https://api.github.com"}else{"https://gitlab.com"},
        "external_id":null,"verify_tls":true,"ca_cert_pem":null,"enabled":true,"created_at":"","updated_at":"",
        "potential_capabilities":if provider==Provider::GitHub{vec!["repository_read","git_history"]}else{potential(provider,"public")},
        "permission_scope":scope(provider,true),"preferred_selector":"public","selector_stability":"stable_alias"});
    if provider == Provider::GitHub {
        public["transport_auth"] = json!(if !reader.is_empty() {
            "authenticated_reader"
        } else if anonymous {
            "anonymous"
        } else {
            "unavailable"
        });
        public["reader_selector"] = json!(if reader.is_empty() { "none" } else { reader });
        public["anonymous_fallback"] = json!(anonymous);
    }
    accounts.push(public);
    Ok(json!({"count":accounts.len(),"accounts":accounts}))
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
        let original = list(
            &Directory(json!({"sources":[owner.clone()],"count":1})),
            Provider::GitHub,
            "",
            true,
        )
        .await
        .unwrap();
        let migrated = list(
            &Directory(json!({"accounts":[owner],"count":1})),
            Provider::GitHub,
            "",
            true,
        )
        .await
        .unwrap();
        assert_eq!(original, migrated);
        assert_eq!(migrated["count"], 2); // selected App + explicit public reader
        assert_eq!(migrated["accounts"][0]["preferred_selector"], "example");
        assert_eq!(migrated["accounts"][0]["auth_type"], "github_app");
        assert_eq!(migrated["accounts"][1]["id"], "public");
        assert!(!migrated.to_string().contains("must-not-leak"));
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
