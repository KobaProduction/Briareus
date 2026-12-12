use super::{GitLab, read::ReadClient};
mod operations;
use briareus_git::{
    ci::{self, CiOperation, log_tail},
    files::binary_result,
    read::selected_account,
};
use briareus_hand_core::{
    AccountDirectory, HandError,
    http::{
        ApiSegment::{self, Literal, Opaque},
        JsonResponse,
    },
};
use reqwest::Method;
use serde_json::{Value, json};
pub(super) struct Api<'a> {
    pub(super) client: ReadClient,
    pub(super) project: &'a str,
}
impl Api<'_> {
    pub(super) async fn call(
        &self,
        method: Method,
        path: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        payload: Option<&Value>,
    ) -> Result<JsonResponse, HandError> {
        let mut segments = vec![Literal("projects"), Opaque(self.project.trim())];
        segments.extend_from_slice(path);
        if method == Method::GET {
            self.client.get(&segments, query).await
        } else {
            self.client
                .authenticated
                .as_ref()
                .ok_or(HandError::Forbidden)?
                .json_response(method, &segments, query, payload)
                .await
        }
    }
    async fn bytes(&self, path: &[ApiSegment<'_>], max: usize) -> Result<Vec<u8>, HandError> {
        let mut segments = vec![Literal("projects"), Opaque(self.project.trim())];
        segments.extend_from_slice(path);
        self.client
            .raw_client()
            .read_bytes(&segments, &[], max)
            .await
    }
    async fn run_action(&self, id: i64, action: &str) -> Result<Value, HandError> {
        let r = self
            .call(
                Method::POST,
                &[
                    Literal("pipelines"),
                    Literal(&id.to_string()),
                    Literal(action),
                ],
                &[],
                None,
            )
            .await?;
        Ok(json!({"profile_id":self.client.account_id,"project":self.project,"pipeline":r.body}))
    }
}
fn array(v: &Value) -> Result<&Vec<Value>, HandError> {
    v.as_array().ok_or(HandError::InvalidResponse)
}
impl GitLab {
    pub(super) async fn ci_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: CiOperation,
    ) -> Result<Value, HandError> {
        let project = operation.repository().to_owned();
        let account = selected_account(directory, operation.account_id()).await?;
        super::require_job_operation(
            account.as_ref(),
            matches!(&operation, CiOperation::DownloadJobArtifacts(_)),
        )?;
        let api = Api {
            client: ReadClient::new(self, account)?,
            project: &project,
        };
        if !operation.is_read() && api.client.authenticated.is_none() {
            return Err(HandError::Forbidden);
        }
        let result = api.execute_ci(operation).await?;
        Ok(api.client.annotate(result))
    }
}
