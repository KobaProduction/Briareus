//! Resolve the selected account for each invocation, then use the provider.
//! The application layer neither stores credentials nor issues authorization.
use std::future::Future;

use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};

use crate::{
    accounts::AccountOperation,
    ci::CiOperation,
    collaboration::Collaboration,
    domain::{ForkInput, ForkResult, ForkTarget, Provider},
    local_git::LocalOperation,
    mutation::MutationOperation,
    policy::CommitIdentity,
    provision::CreateOperation,
    read::{ReadOperation, public_selector, selected_account},
    review::ReviewOperation,
};
use serde_json::Value;

pub trait SourceControlProvider: crate::workflow::HandPresentation + Send + Sync {
    fn provider(&self) -> Provider;
    fn workflow_skill(&self) -> &'static str;
    fn source_fingerprint(&self) -> &'static str;
    fn read_tools(&self) -> &'static [&'static str];
    fn read<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReadOperation,
    ) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn collaborate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: Collaboration,
    ) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn ci<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: CiOperation,
    ) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn review<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReviewOperation,
    ) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn account<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: AccountOperation,
    ) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn mutate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: MutationOperation,
    ) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn local_git<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: LocalOperation,
        identity: &CommitIdentity,
    ) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn create(
        &self,
        account: ResolvedAccount,
        operation: CreateOperation,
    ) -> impl Future<Output = Result<Value, HandError>> + Send;
    fn fork(
        &self,
        account: ResolvedAccount,
        target: ForkTarget,
    ) -> impl Future<Output = Result<ForkResult, HandError>> + Send;
}

pub struct SourceControl<D, P> {
    directory: D,
    provider: P,
}

impl<D: AccountDirectory, P: SourceControlProvider> SourceControl<D, P> {
    pub fn new(directory: D, provider: P) -> Result<Self, HandError> {
        if directory.provider() != provider.provider().id() {
            return Err(HandError::Configuration);
        }
        Ok(Self {
            directory,
            provider,
        })
    }

    pub fn provider(&self) -> Provider {
        self.provider.provider()
    }

    pub fn presentation(&self) -> &'static crate::workflow::Presentation {
        self.provider.presentation()
    }

    pub fn workflow_skill(&self) -> &'static str {
        self.provider.workflow_skill()
    }
    pub fn source_fingerprint(&self) -> &'static str {
        self.provider.source_fingerprint()
    }

    pub fn read_tools(&self) -> &'static [&'static str] {
        self.provider.read_tools()
    }

    pub(crate) async fn execute(
        &self,
        provider: Provider,
        name: &str,
        arguments: Value,
    ) -> Result<Value, HandError> {
        if Collaboration::tools(provider).contains(&name) {
            return self.collaborate(name, arguments).await;
        }
        if CiOperation::tools(provider).contains(&name) {
            return self.ci(name, arguments).await;
        }
        if ReviewOperation::tools(provider).contains(&name) {
            return self.review(name, arguments).await;
        }
        if AccountOperation::tools(provider).contains(&name) {
            return self.account(name, arguments).await;
        }
        if MutationOperation::tools(provider).contains(&name) {
            return self.mutate(name, arguments).await;
        }
        self.read(name, arguments).await
    }

    pub async fn read(&self, name: &str, args: Value) -> Result<Value, HandError> {
        if !self.read_tools().contains(&name) {
            return Err(HandError::Invalid("unknown tool".into()));
        }
        let operation = ReadOperation::parse(self.provider(), name, args)?;
        self.provider.read(&self.directory, operation).await
    }

    pub async fn collaborate(&self, name: &str, args: Value) -> Result<Value, HandError> {
        let operation = Collaboration::parse(self.provider(), name, args)?;
        self.provider.collaborate(&self.directory, operation).await
    }

    pub async fn ci(&self, name: &str, args: Value) -> Result<Value, HandError> {
        let operation = CiOperation::parse(self.provider(), name, args)?;
        self.provider.ci(&self.directory, operation).await
    }

    pub async fn review(&self, name: &str, args: Value) -> Result<Value, HandError> {
        let operation = ReviewOperation::parse(self.provider(), name, args)?;
        self.provider.review(&self.directory, operation).await
    }

    pub async fn account(&self, name: &str, args: Value) -> Result<Value, HandError> {
        self.provider
            .account(
                &self.directory,
                AccountOperation::parse(self.provider(), name, args)?,
            )
            .await
    }

    pub async fn mutate(&self, name: &str, args: Value) -> Result<Value, HandError> {
        self.provider
            .mutate(
                &self.directory,
                MutationOperation::parse(self.provider(), name, args)?,
            )
            .await
    }

    pub async fn local_git(
        &self,
        name: &str,
        args: Value,
        identity: &CommitIdentity,
    ) -> Result<Value, HandError> {
        self.provider
            .local_git(
                &self.directory,
                LocalOperation::parse(self.provider(), name, args)?,
                identity,
            )
            .await
    }

    pub async fn create(&self, args: Value) -> Result<Value, HandError> {
        let operation = CreateOperation::parse(self.provider(), args)?;
        let account = selected_account(&self.directory, operation.account_id())
            .await?
            .ok_or_else(|| HandError::Invalid("public access cannot create repositories".into()))?;
        self.provider.create(account, operation).await
    }

    pub async fn fork_repository(&self, input: ForkInput) -> Result<ForkResult, HandError> {
        let target = ForkTarget::parse(self.provider.provider(), &input)?;
        if public_selector(&input.account_id) {
            return Err(HandError::Invalid(
                "anonymous access cannot create forks".into(),
            ));
        }
        let account = self.directory.resolve(&input.account_id).await?;
        if !account.enabled
            || account.provider != self.provider.provider().id()
            || account.credential.is_empty()
        {
            return Err(HandError::AccountUnavailable);
        }
        self.provider.fork(account, target).await
    }
}
