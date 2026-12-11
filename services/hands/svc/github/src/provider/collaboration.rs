use super::{GitHub, OperationMode, accounts::required_repo, ci::Api};
mod operations;
use briareus_git::{
    collaboration::{
        self, Collaboration, comment_payload, issue_payload, require_comment_deletion, require_page,
    },
    domain::Provider,
    read::selected_account,
};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp, http::ApiSegment::Literal};
use reqwest::Method;
use serde_json::{Value, json};

impl GitHub {
    pub(super) async fn write_client<D: AccountDirectory>(
        &self,
        directory: &D,
        selector: &str,
        owner: &str,
        repo: &str,
    ) -> Result<JsonHttp, HandError> {
        let account = selected_account(directory, selector)
            .await?
            .ok_or(HandError::Forbidden)?;
        self.selected_repository_client(&account, owner, repo).await
    }

    pub(super) async fn collaborate_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        let repository = operation.repository().trim().to_owned();
        let (owner, repo) = required_repo(&repository)?;
        let mode = if operation.is_read() {
            OperationMode::Read
        } else {
            OperationMode::Write
        };
        let (http, fallback) = self
            .operation_client(directory, operation.account_id(), (owner, repo), mode)
            .await?;
        let api = Api { http, owner, repo };
        let mut result = api.execute_collaboration(&repository, operation).await?;
        if fallback {
            result["access_mode"] = json!("public_read_fallback");
        }
        Ok(result)
    }
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn compact_issue(v: &Value) -> Value {
    json!({"number":v["number"].as_i64().unwrap_or_default(),"title":text(&v["title"]),"state":text(&v["state"]),"body":text(&v["body"]),"html_url":text(&v["html_url"])})
}
fn issue_result(repo: &str, data: Value) -> Result<Value, HandError> {
    if !data.is_object() {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"repository":repo,"issue":compact_issue(&data)}))
}

#[cfg(test)]
mod projection_contracts {
    use super::*;

    #[test]
    fn issue_creation_rejects_non_object_receipts() {
        assert!(issue_result("o/r", json!(null)).is_err());
        assert_eq!(
            issue_result("o/r", json!({"number":3})).unwrap()["issue"]["number"],
            3
        );
    }
}
