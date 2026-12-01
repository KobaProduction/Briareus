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

impl CreateOperation {
    pub fn parse(provider: Provider, args: Value) -> Result<Self, HandError> {
        match provider {
            Provider::GitHub => {
                let mut v: GitHubCreate = parse(args)?;
                v.owner = v.owner.trim().to_owned();
                v.name = v.name.trim().to_owned();
                if !github_owner(&v.owner) {
                    return Err(HandError::Invalid(
                        "owner must be a valid GitHub account login".into(),
                    ));
                }
                if !github_name(&v.name) {
                    return Err(HandError::Invalid(
                        "name must be a valid repository name without slashes".into(),
                    ));
                }
                Ok(Self::GitHub(v))
            }
            Provider::GitLab => {
                let mut v: GitLabCreate = parse(args)?;
                v.name = v.name.trim().to_owned();
                v.path = if v.path.is_empty() {
                    v.name.clone()
                } else {
                    v.path.trim().to_owned()
                };
                v.namespace = v.namespace.trim().trim_matches('/').to_owned();
                if v.name.is_empty() || v.name.chars().count() > 255 {
                    return Err(HandError::Invalid(
                        "project name must contain between 1 and 255 characters".into(),
                    ));
                }
                if !slug(&v.path, false) || v.path.ends_with(['.', '-']) {
                    return Err(HandError::Invalid(
                        "path must be a GitLab project slug without slashes".into(),
                    ));
                }
                if !matches!(v.visibility.as_str(), "private" | "internal" | "public") {
                    return Err(HandError::Invalid(
                        "visibility must be private, internal, or public".into(),
                    ));
                }
                Ok(Self::GitLab(v))
            }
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
}
