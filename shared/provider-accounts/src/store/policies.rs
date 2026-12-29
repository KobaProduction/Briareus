use super::*;

fn active_account_revision<'a>(
    accounts: &'a [AccountPublic],
    id: &str,
) -> Result<&'a str, ProviderAccountError> {
    accounts
        .iter()
        .find(|a| a.id == id && a.enabled)
        .map(|a| a.updated_at.as_str())
        .ok_or(ProviderAccountError::Unavailable)
}
impl ProviderAccountStore {
    /// Live GitHub/GitLab enforcement reads its own durable policy, not the
    /// optional Control Panel. No policy row means fail closed, never defaults.
    pub async fn git_policy(&self) -> Result<GitRuntimePolicy, ProviderAccountError> {
        if !matches!(self.owner, ProviderHand::Github | ProviderHand::Gitlab) {
            return Err(ProviderAccountError::Invalid);
        }
        self.require_active().await?;
        let (revision, local_first_guidance, local_git_transport_enabled, remote_source_mutations_enabled): (i64, bool, bool, bool) =
            sqlx::query_as("SELECT revision,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled FROM git_runtime_policy WHERE id=1")
                .fetch_one(&self.pool)
                .await?;
        let value = GitRuntimePolicy {
            revision,
            local_first_guidance,
            local_git_transport_enabled,
            remote_source_mutations_enabled,
        };
        value.validate()?;
        Ok(value)
    }

    async fn persist_git_policy(
        tx: &mut Transaction<'_, Postgres>,
        expected_revision: i64,
        policy: &GitRuntimePolicy,
    ) -> Result<(), ProviderAccountError> {
        let updated = sqlx::query("UPDATE git_runtime_policy SET revision=$1,local_first_guidance=$2,local_git_transport_enabled=$3,remote_source_mutations_enabled=$4 WHERE id=1 AND revision=$5")
            .bind(policy.revision)
            .bind(policy.local_first_guidance)
            .bind(policy.local_git_transport_enabled)
            .bind(policy.remote_source_mutations_enabled)
            .bind(expected_revision)
            .execute(&mut **tx)
            .await?;
        require_one_write(updated)
    }

    async fn persist_signoz_policy(
        tx: &mut Transaction<'_, Postgres>,
        expected_revision: i32,
        policy: &SignozRuntimePolicy,
        grants_json: String,
    ) -> Result<(), ProviderAccountError> {
        let updated = sqlx::query(
            "UPDATE signoz_alert_policy SET grants_json=$1,revision=$2 WHERE id=1 AND revision=$3",
        )
        .bind(grants_json)
        .bind(policy.revision)
        .bind(expected_revision)
        .execute(&mut **tx)
        .await?;
        require_one_write(updated)
    }

    /// Revision-checked mutation holds the owner activation lock until commit.
    pub async fn update_git_policy(
        &self,
        expected_revision: i64,
        new: GitRuntimePolicy,
    ) -> Result<GitRuntimePolicy, ProviderAccountError> {
        if !matches!(self.owner, ProviderHand::Github | ProviderHand::Gitlab)
            || !(1..i64::MAX).contains(&expected_revision)
            || new.revision != expected_revision + 1
        {
            return Err(ProviderAccountError::Invalid);
        }
        new.validate()?;
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        Self::persist_git_policy(&mut tx, expected_revision, &new).await?;
        tx.commit().await?;
        Ok(new)
    }

    pub async fn signoz_policy(&self) -> Result<SignozRuntimePolicy, ProviderAccountError> {
        if self.owner != ProviderHand::Signoz {
            return Err(ProviderAccountError::Invalid);
        }
        self.require_active().await?;
        let (grants_json, revision): (String, i32) =
            sqlx::query_as("SELECT grants_json,revision FROM signoz_alert_policy WHERE id=1")
                .fetch_one(&self.pool)
                .await?;
        if grants_json.len() > 256 * 1024 {
            return Err(ProviderAccountError::Storage);
        }
        let policy = SignozRuntimePolicy {
            grants: serde_json::from_str(&grants_json)
                .map_err(|_| ProviderAccountError::Storage)?,
            revision,
        };
        policy.validate()?;
        Ok(policy)
    }

    fn signoz_grants_json(new: &SignozRuntimePolicy) -> Result<String, ProviderAccountError> {
        new.validate()?;
        let grants =
            serde_json::to_string(&new.grants).map_err(|_| ProviderAccountError::Invalid)?;
        if grants.len() > 256 * 1024 {
            return Err(ProviderAccountError::Invalid);
        }
        Ok(grants)
    }

    pub async fn update_signoz_policy(
        &self,
        expected_revision: i32,
        new: SignozRuntimePolicy,
    ) -> Result<SignozRuntimePolicy, ProviderAccountError> {
        if self.owner != ProviderHand::Signoz
            || !(1..i32::MAX).contains(&expected_revision)
            || new.revision != expected_revision + 1
        {
            return Err(ProviderAccountError::Invalid);
        }
        let grants = Self::signoz_grants_json(&new)?;
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        Self::persist_signoz_policy(&mut tx, expected_revision, &new, grants).await?;
        tx.commit().await?;
        Ok(new)
    }

    /// Check current owner-local alert policy and active account metadata.
    /// A revoked account or stale account revision never grants a mutation.
    pub async fn signoz_grant(
        &self,
        account_id: &str,
        account_revision: &str,
    ) -> Result<(bool, bool), ProviderAccountError> {
        let policy = self.signoz_policy().await?;
        let accounts = self.list().await?;
        if active_account_revision(&accounts, account_id)? != account_revision {
            return Err(ProviderAccountError::Conflict);
        }
        let grant = policy.grants.iter().find(|grant| {
            grant.account_id == account_id && grant.account_revision == account_revision
        });
        Ok((
            grant.is_some(),
            grant.is_some_and(|g| g.test_notifications_enabled),
        ))
    }
}
