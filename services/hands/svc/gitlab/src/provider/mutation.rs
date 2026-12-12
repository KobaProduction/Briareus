use super::{GitLab, ci::Api, read::ReadClient};
mod operations;
use briareus_git::{
    files::encode_content,
    mutation::{self, MutationOperation, require_branch},
    read::{FileEncoding, selected_account},
};
use briareus_hand_core::{
    AccountDirectory, HandError,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};

struct MutationContext<'a, 'r> {
    provider: &'a GitLab,
    api: Api<'r>,
    project: &'r str,
}

impl GitLab {
    pub(super) async fn mutate_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: MutationOperation,
    ) -> Result<Value, HandError> {
        let project = operation.repository().to_owned();
        let account = selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::Forbidden)?;
        super::require_job_operation(Some(&account), false)?;
        let api = Api {
            client: ReadClient::new(self, Some(account))?,
            project: &project,
        };
        let context = MutationContext {
            provider: self,
            api,
            project: &project,
        };
        context.execute(operation).await
    }
}
