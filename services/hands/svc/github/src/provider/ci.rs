use super::{GitHub, OperationMode, accounts::required_repo};
mod operations;
use briareus_git::{
    ci::{self, CiOperation, log_tail},
    files::binary_result,
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp,
    http::{
        ApiSegment::{self, Literal, Opaque},
        JsonResponse,
    },
};
use reqwest::Method;
use serde_json::{Value, json};

pub(super) struct Api<'a> {
    pub(super) http: JsonHttp,
    pub(super) owner: &'a str,
    pub(super) repo: &'a str,
}
impl Api<'_> {
    pub(super) async fn call(
        &self,
        method: Method,
        path: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        payload: Option<&Value>,
    ) -> Result<JsonResponse, HandError> {
        let mut segments = vec![Literal("repos"), Literal(self.owner), Literal(self.repo)];
        segments.extend_from_slice(path);
        self.http
            .json_response(method, &segments, query, payload)
            .await
    }
    async fn bytes(&self, path: &[ApiSegment<'_>], max: usize) -> Result<Vec<u8>, HandError> {
        let mut segments = vec![Literal("repos"), Literal(self.owner), Literal(self.repo)];
        segments.extend_from_slice(path);
        self.http.read_resource_bytes(&segments, &[], max).await
    }
    async fn run_action(&self, repo: &str, id: i64, action: &str) -> Result<Value, HandError> {
        let r = self
            .call(
                Method::POST,
                &[
                    Literal("actions"),
                    Literal("runs"),
                    Literal(&id.to_string()),
                    Literal(action),
                ],
                &[],
                None,
            )
            .await?;
        Ok(json!({"repository":repo,"run_id":id,"status":r.status}))
    }
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn number(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn objects<'a>(v: &'a Value, key: &str) -> Result<impl Iterator<Item = &'a Value>, HandError> {
    if !v.is_object() {
        return Err(HandError::InvalidResponse);
    }
    Ok(v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v.is_object()))
}
impl GitHub {
    pub(super) async fn ci_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: CiOperation,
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
        let mut result = api.execute_ci(&repository, operation).await?;
        if fallback {
            result["access_mode"] = json!("public_read_fallback");
        }
        Ok(result)
    }
}
