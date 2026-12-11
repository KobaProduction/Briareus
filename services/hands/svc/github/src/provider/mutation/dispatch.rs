use super::*;

impl MutationContext<'_, '_> {
    pub(super) async fn execute(&self, operation: MutationOperation) -> Result<Value, HandError> {
        match operation {
            MutationOperation::CreateBranch(v) => self.create_branch(v).await,
            MutationOperation::DeleteBranch(v) => self.delete_branch(v).await,
            MutationOperation::GitHubRenameBranch(v) => self.rename_branch(v).await,
            MutationOperation::GitHubFastForward(v) => self.fast_forward(v).await,
            MutationOperation::GitHubResetBranch(v) => self.reset_branch(v).await,
            MutationOperation::CreateTag(v) => self.create_tag(v).await,
            MutationOperation::DeleteTag(v) => self.delete_tag(v).await,
            MutationOperation::GitHubMergeBranch(v) => self.merge_branch(v).await,
            operation => self.execute_contents(operation).await,
        }
    }

    async fn execute_contents(&self, operation: MutationOperation) -> Result<Value, HandError> {
        match operation {
            MutationOperation::GitHubPutFile(v) => self.put_file(v).await,
            MutationOperation::GitHubDeleteFile(v) => self.delete_file(v).await,
            MutationOperation::GitHubCommitFiles(v) => {
                let branch = self.branch(&v.branch)?;
                self.api.atomic_changes(v, &branch, self).await
            }
            MutationOperation::GitHubCopyFiles(v) => {
                let branch = self.branch(&v.branch)?;
                self.api.copy_changes(v, &branch, self).await
            }
            operation => self.execute_advanced(operation).await,
        }
    }

    async fn execute_advanced(&self, operation: MutationOperation) -> Result<Value, HandError> {
        let provider = self.provider;
        let account = self.account;
        let api = &self.api;
        let repository = self.repository;
        match operation {
            MutationOperation::RewriteBranchIdentity(v) => {
                provider.rewrite_linear(api, account, repository, v).await
            }
            MutationOperation::RewriteBranchIdentityGraph(v) => {
                provider.rewrite_graph(api, account, repository, v).await
            }
            MutationOperation::RepointReservedBranch(v) => {
                provider.repoint(api, account, repository, v).await
            }
            MutationOperation::GitHubUpdatePullBranch(v) => self.update_pull_branch(v).await,
            _ => Err(invalid("unknown GitHub source mutation")),
        }
    }
}
