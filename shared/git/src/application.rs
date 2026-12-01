//! Resolve the selected account for each invocation, then use the provider.
//! The application layer neither stores credentials nor issues authorization.
use std::future::Future;

use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};

use crate::{
    domain::{ForkInput, ForkResult, ForkTarget, Provider},
    provision::CreateOperation,
    read::{ReadOperation, public_selector, selected_account},
};
use serde_json::Value;

pub trait SourceControlProvider: Send + Sync {
    fn provider(&self) -> Provider;
    fn read_tools(&self) -> &'static [&'static str];
    fn read<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReadOperation,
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

    pub fn read_tools(&self) -> &'static [&'static str] {
        self.provider.read_tools()
    }

    pub async fn read(&self, name: &str, args: Value) -> Result<Value, HandError> {
        if !self.read_tools().contains(&name) {
            return Err(HandError::Invalid("unknown tool".into()));
        }
        let operation = ReadOperation::parse(self.provider(), name, args)?;
        self.provider.read(&self.directory, operation).await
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
