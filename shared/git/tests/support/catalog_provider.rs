use super::*;

#[path = "../../../../services/hands/svc/github/src/presentation.rs"]
mod github;
#[path = "../../../../services/hands/svc/gitlab/src/presentation.rs"]
mod gitlab;

impl briareus_git::workflow::HandPresentation for ProviderFixture {
    fn presentation(&self) -> &'static briareus_git::workflow::Presentation {
        match self.provider {
            Provider::GitHub => &github::HAND,
            Provider::GitLab => &gitlab::HAND,
        }
    }
}

pub(super) struct ProviderFixture {
    pub(super) provider: Provider,
    pub(super) calls: Arc<AtomicUsize>,
}

impl SourceControlProvider for ProviderFixture {
    fn workflow_skill(&self) -> &'static str {
        "# Isolated test workflow"
    }
    fn source_fingerprint(&self) -> &'static str {
        "src-000000000000"
    }

    fn provider(&self) -> Provider {
        self.provider
    }
    fn read_tools(&self) -> &'static [&'static str] {
        match self.provider {
            Provider::GitHub => briareus_git::read::GITHUB_READS,
            Provider::GitLab => briareus_git::read::GITLAB_READS,
        }
    }

    async fn read<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::read::ReadOperation,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn collaborate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::collaboration::Collaboration,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn ci<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::ci::CiOperation,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn review<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::review::ReviewOperation,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn account<D: AccountDirectory>(
        &self,
        directory: &D,
        _operation: briareus_git::accounts::AccountOperation,
    ) -> Result<Value, HandError> {
        directory.sources().await
    }
    async fn mutate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::mutation::MutationOperation,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        Ok(json!({"account_id":account.id,"repository":operation.repository()}))
    }

    async fn local_git<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: briareus_git::local_git::LocalOperation,
        identity: &briareus_git::policy::CommitIdentity,
    ) -> Result<Value, HandError> {
        let account = briareus_git::read::selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::AccountUnavailable)?;
        identity.require_account(&account.id)?;
        let (name, email) = identity
            .configured()
            .unwrap_or(("Provider Fixture", "provider@example.test"));
        Ok(json!({"account_id":account.id,"git_identity":{"name":name,"email":email}}))
    }
    async fn create(
        &self,
        account: ResolvedAccount,
        _operation: briareus_git::provision::CreateOperation,
    ) -> Result<Value, HandError> {
        Ok(json!({"created":true,"account_id":account.id}))
    }

    async fn fork(
        &self,
        account: ResolvedAccount,
        target: ForkTarget,
    ) -> Result<ForkResult, HandError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let fork = AcceptedFork::new(
            &target,
            &account.id,
            briareus_git::domain::ForkAcceptance {
                repository: target.destination(),
                id: 7,
                url: None,
                ready: false,
                message: "fixture accepted",
            },
        )?;
        Ok(fixture_fork_result(self.provider, fork))
    }
}
