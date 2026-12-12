use super::{GitLab, ci::Api, read::ReadClient};
mod operations;
use briareus_git::{
    collaboration::{
        self, Collaboration, NoteTarget, comment_payload, issue_payload, require_comment_deletion,
    },
    domain::Provider,
    read::selected_account,
};
use briareus_hand_core::{
    AccountDirectory, HandError,
    http::{
        ApiSegment::{Literal, Opaque},
        JsonResponse,
    },
};
use reqwest::Method;
use serde_json::{Value, json};

fn notes(target: NoteTarget, iid: i64, note_id: Option<i64>) -> Result<Vec<String>, HandError> {
    if iid < 1 {
        return Err(HandError::Invalid("iid must be positive".into()));
    }
    let mut path = vec![target.collection().into(), iid.to_string(), "notes".into()];
    if let Some(id) = note_id {
        path.push(id.to_string());
    }
    Ok(path)
}

impl GitLab {
    pub(super) async fn collaborate_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        let project = operation.repository().to_owned();
        let account = selected_account(directory, operation.account_id()).await?;
        super::require_job_operation(
            account.as_ref(),
            matches!(&operation, Collaboration::GitLabListNotes(v) if matches!(v.target, NoteTarget::MergeRequest)),
        )?;
        let client = ReadClient::new(self, account)?;
        if !operation.is_read() && client.authenticated.is_none() {
            return Err(HandError::Forbidden);
        }
        let api = Api {
            client,
            project: &project,
        };
        let result = api.execute_collaboration(operation).await?;
        Ok(api.client.annotate(result))
    }
}
