//! Resolve the selected account for each invocation, then use the provider.
//! The application layer neither stores credentials nor issues authorization.
use std::future::Future;

use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};

use crate::domain::{ForkInput, ForkResult, ForkTarget, Provider};

pub trait ForkProvider: Send + Sync {
    fn provider(&self) -> Provider;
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

impl<D: AccountDirectory, P: ForkProvider> SourceControl<D, P> {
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

    pub async fn fork_repository(&self, input: ForkInput) -> Result<ForkResult, HandError> {
        let target = ForkTarget::parse(self.provider.provider(), &input)?;
        if input.account_id == "public" {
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
