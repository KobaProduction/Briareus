//! Repository/project creation with the existing explicit destination contract.
use briareus_hand_core::HandError;
use serde::Deserialize;
use serde_json::Value;

use crate::domain::{Provider, github_name, github_owner, slug};

fn yes() -> bool {
    true
}
fn private() -> String {
    "private".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubCreate {
    pub account_id: String,
    pub owner: String,
    pub name: String,
    #[serde(default = "yes")]
    pub private: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub auto_init: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabCreate {
    pub account_id: String,
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub namespace: String,
    #[serde(default = "private")]
    pub visibility: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub initialize_with_readme: bool,
}

pub enum CreateOperation {
    GitHub(GitHubCreate),
    GitLab(GitLabCreate),
}

fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
    serde_json::from_value(args)
        .map_err(|_| HandError::Invalid("invalid repository creation arguments".into()))
}

fn parse_github(args: Value) -> Result<GitHubCreate, HandError> {
    let mut request: GitHubCreate = parse(args)?;
    request.owner = request.owner.trim().to_owned();
    request.name = request.name.trim().to_owned();
    if !github_owner(&request.owner) {
        return Err(HandError::Invalid(
            "owner must be a valid GitHub account login".into(),
        ));
    }
    if !github_name(&request.name) {
        return Err(HandError::Invalid(
            "name must be a valid repository name without slashes".into(),
        ));
    }
    Ok(request)
}

fn parse_gitlab(args: Value) -> Result<GitLabCreate, HandError> {
    let mut request: GitLabCreate = parse(args)?;
    request.name = request.name.trim().to_owned();
    request.path = if request.path.is_empty() {
        request.name.clone()
    } else {
        request.path.trim().to_owned()
    };
    request.namespace = request.namespace.trim().trim_matches('/').to_owned();
    validate_gitlab(&request)?;
    Ok(request)
}

fn validate_gitlab(request: &GitLabCreate) -> Result<(), HandError> {
    if request.name.is_empty() || request.name.chars().count() > 255 {
        return Err(HandError::Invalid(
            "project name must contain between 1 and 255 characters".into(),
        ));
    }
    if !slug(&request.path, false) || request.path.ends_with(['.', '-']) {
        return Err(HandError::Invalid(
            "path must be a GitLab project slug without slashes".into(),
        ));
    }
    if !supports_visibility(&request.visibility) {
        return Err(HandError::Invalid(
            "visibility must be private, internal, or public".into(),
        ));
    }
    Ok(())
}

fn supports_visibility(visibility: &str) -> bool {
    matches!(visibility, "private" | "internal" | "public")
}

impl CreateOperation {
    pub fn parse(provider: Provider, args: Value) -> Result<Self, HandError> {
        match provider {
            Provider::GitHub => parse_github(args).map(Self::GitHub),
            Provider::GitLab => parse_gitlab(args).map(Self::GitLab),
        }
    }

    pub fn account_id(&self) -> &str {
        match self {
            Self::GitHub(v) => &v.account_id,
            Self::GitLab(v) => &v.account_id,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn exact_private_defaults_and_invalid_destinations() {
        assert_github_defaults();
        assert_gitlab_defaults();
        assert_invalid_destinations();
    }

    fn assert_github_defaults() {
        let CreateOperation::GitHub(v) = CreateOperation::parse(
            Provider::GitHub,
            json!({"account_id":"a","owner":" team ","name":" repo "}),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            (v.owner.as_str(), v.name.as_str(), v.private, v.auto_init),
            ("team", "repo", true, false)
        );
    }

    fn assert_gitlab_defaults() {
        let CreateOperation::GitLab(v) = CreateOperation::parse(
            Provider::GitLab,
            json!({"account_id":"a","name":"copy","namespace":" /team/sub/ "}),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            (
                v.name.as_str(),
                v.path.as_str(),
                v.namespace.as_str(),
                v.visibility.as_str()
            ),
            ("copy", "copy", "team/sub", "private")
        );
    }

    fn assert_invalid_destinations() {
        for args in [
            json!({"account_id":"a","owner":"../team","name":"repo"}),
            json!({"account_id":"a","owner":"team","name":".."}),
        ] {
            assert!(CreateOperation::parse(Provider::GitHub, args).is_err());
        }
        assert!(
            CreateOperation::parse(
                Provider::GitLab,
                json!({"account_id":"a","name":"copy","path":"bad/name"})
            )
            .is_err()
        );
    }

    #[test]
    fn gitlab_preserves_explicit_path_and_visibility() {
        let CreateOperation::GitLab(v) = CreateOperation::parse(
            Provider::GitLab,
            json!({"account_id":"a","name":" Display Name ","path":" real-name ","visibility":"internal"}),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            (v.name.as_str(), v.path.as_str()),
            ("Display Name", "real-name")
        );
        assert_eq!(v.visibility, "internal");
    }
}
