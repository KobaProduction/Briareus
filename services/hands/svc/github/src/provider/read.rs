use briareus_git::{
    files::{content_fields, decode_content},
    read::{self, ReadOperation, selected_account},
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp,
    http::ApiSegment::{self, Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};

use super::{GitHub, accounts::required_repo};
mod operations;
use operations::ReadContext;

impl GitHub {
    async fn public_reader<D: AccountDirectory>(
        &self,
        directory: &D,
        owner: &str,
        repo: &str,
    ) -> Result<JsonHttp, HandError> {
        let access = self.public_transport(directory).await?;
        let metadata = access
            .http
            .json(Method::GET, &["repos", owner, repo], &[], None)
            .await
            .map_err(HandError::resource_rejection)?;
        if metadata["private"].as_bool() != Some(false) {
            return Err(HandError::Forbidden);
        }
        Ok(access.http)
    }

    async fn app_read_client<D: AccountDirectory>(
        &self,
        directory: &D,
        account: &briareus_hand_core::ResolvedAccount,
        owner: &str,
        repo: &str,
    ) -> Result<(JsonHttp, bool), HandError> {
        let jwt = self.jwt_client(account)?;
        match super::repository_installation(&jwt, owner, repo).await {
            Err(HandError::UpstreamStatus(404)) => self
                .public_reader(directory, owner, repo)
                .await
                .map(|http| (http, true)),
            Ok(id) => self
                .installation_client(account, &jwt, id)
                .await
                .map(|http| (http, false)),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn read_client<D: AccountDirectory>(
        &self,
        directory: &D,
        selector: &str,
        owner: &str,
        repo: &str,
    ) -> Result<(JsonHttp, bool), HandError> {
        let Some(account) = selected_account(directory, selector).await? else {
            return self
                .public_reader(directory, owner, repo)
                .await
                .map(|http| (http, true));
        };
        match account.auth_type.as_str() {
            "github_token" => self
                .scoped_client(&account, "user_token", account.credential.trim())
                .map(|http| (http, false)),
            "github_app" => self.app_read_client(directory, &account, owner, repo).await,
            _ => Err(HandError::Invalid(
                "unsupported GitHub authentication".into(),
            )),
        }
    }

    pub(super) async fn read_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReadOperation,
    ) -> Result<Value, HandError> {
        let repository = operation
            .repository()
            .ok_or(HandError::Configuration)?
            .trim()
            .to_owned();
        let (owner, repo) = required_repo(&repository)?;
        let (http, public) = self
            .read_client(directory, operation.account_id(), owner, repo)
            .await?;
        let fallback = public && !briareus_git::read::public_selector(operation.account_id());
        let context = ReadContext::new(self, http, &repository, (owner, repo), public);
        let mut result = context.execute_read(operation).await?;
        if fallback {
            result["access_mode"] = json!("public_read_fallback");
        }
        Ok(result)
    }
}

async fn get(
    http: &JsonHttp,
    owner: &str,
    repo: &str,
    path: &[ApiSegment<'_>],
    query: &[(&str, &str)],
) -> Result<Value, HandError> {
    let mut segments = vec![Literal("repos"), Literal(owner), Literal(repo)];
    segments.extend_from_slice(path);
    Ok(http
        .json_response(Method::GET, &segments, query, None)
        .await
        .map_err(HandError::resource_rejection)?
        .body)
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|v| !v.is_empty())
}
fn objects(data: &Value) -> Result<impl Iterator<Item = &Value>, HandError> {
    Ok(data
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .filter(|v| v.is_object()))
}
fn identity(item: &Value, actor: &Value) -> Value {
    json!({"name":string(&item["name"]),"email":string(&item["email"]),"date":string(&item["date"]),
        "login":nonempty(&actor["login"]),"id":if actor["id"].is_null(){Value::Null}else{json!(actor["id"].as_i64().unwrap_or_default())},
        "type":nonempty(&actor["type"])})
}
fn verification(item: &Value, material: bool) -> Value {
    let mut value = json!({"verified":item["verified"].as_bool().unwrap_or(false),"reason":string(&item["reason"]),
        "verified_at":item["verified_at"],"signature_present":nonempty(&item["signature"]).is_some(),
        "payload_present":nonempty(&item["payload"]).is_some()});
    if material {
        value["signature"] = item["signature"].clone();
        value["payload"] = item["payload"].clone();
    }
    value
}

fn commit_parents(item: &Value) -> Vec<String> {
    item["parents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|value| value.is_object())
        .map(|value| string(&value["sha"]).to_owned())
        .collect()
}

fn commit_file(item: &Value) -> Value {
    json!({"filename":string(&item["filename"]),"status":string(&item["status"]),
        "additions":item["additions"].as_i64().unwrap_or_default(),
        "deletions":item["deletions"].as_i64().unwrap_or_default(),
        "patch":item["patch"]})
}

fn add_commit_material(value: &mut Value, repository: &str, item: &Value, details: &Value) {
    value["repository"] = json!(repository);
    value["tree_sha"] = json!(string(&details["tree"]["sha"]));
    value["files"] = json!(
        item["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|file| file.is_object())
            .map(commit_file)
            .collect::<Vec<_>>()
    );
}

fn commit_projection(repository: &str, item: &Value, material: bool) -> Result<Value, HandError> {
    if !item.is_object() {
        return Err(HandError::InvalidResponse);
    }
    let details = &item["commit"];
    let mut value = json!({"sha":string(&item["sha"]),"message":string(&details["message"]),
        "author":identity(&details["author"],&item["author"]),
        "committer":identity(&details["committer"],&item["committer"]),
        "verification":verification(&details["verification"],material),
        "parents":commit_parents(item)});
    if material {
        add_commit_material(&mut value, repository, item, details);
    }
    Ok(value)
}

#[cfg(test)]
mod tests;
