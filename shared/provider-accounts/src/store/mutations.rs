use super::*;

impl ProviderAccountStore {
    async fn persist_existing_record(
        tx: &mut Transaction<'_, Postgres>,
        public: &AccountPublic,
        encrypted: String,
        expected_revision: i64,
    ) -> Result<(), ProviderAccountError> {
        let updated = sqlx::query(
            "UPDATE owner_accounts SET alias=$1,revision=$2,enabled=$3,public_json=$4,encrypted_credential=$5 WHERE id=$6 AND revision=$7",
        )
        .bind(&public.alias)
        .bind(public.revision)
        .bind(public.enabled)
        .bind(serde_json::to_string(public).map_err(|_| ProviderAccountError::Storage)?)
        .bind(encrypted)
        .bind(&public.id)
        .bind(expected_revision)
        .execute(&mut **tx)
        .await
        .map_err(write_error)?;
        require_one_write(updated)
    }

    async fn update_existing_in_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        input: &mut AccountMutation,
        row: ProviderAccountRow,
    ) -> Result<(), ProviderAccountError> {
        let previous = row.public(self.owner)?;
        require_matching_revision(input, &previous)?;
        let encrypted = match input.credential.take() {
            Some(credential) => self.cipher.encrypt(&credential),
            None if previous.permits_credential_reuse_for(&input.public) => {
                self.cipher.decrypt(&row.encrypted_credential)?;
                row.encrypted_credential
            }
            None => return Err(ProviderAccountError::Credential),
        };
        input.public.updated_at = chrono::Utc::now().to_rfc3339();
        Self::persist_existing_record(tx, &input.public, encrypted, previous.revision).await
    }

    fn prepare_new_account(
        input: &mut AccountMutation,
    ) -> Result<zeroize::Zeroizing<String>, ProviderAccountError> {
        if input.expected_revision.is_some() || input.public.revision != 1 {
            return Err(ProviderAccountError::Conflict);
        }
        let credential = input
            .credential
            .take()
            .ok_or(ProviderAccountError::Credential)?;
        let now = chrono::Utc::now().to_rfc3339();
        input.public.created_at = now.clone();
        input.public.updated_at = now;
        Ok(credential)
    }

    async fn insert_new_in_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        input: &mut AccountMutation,
    ) -> Result<(), ProviderAccountError> {
        let credential = Self::prepare_new_account(input)?;
        let public_json =
            serde_json::to_string(&input.public).map_err(|_| ProviderAccountError::Storage)?;
        insert_account_record(
            tx,
            &input.public,
            &public_json,
            self.cipher.encrypt(&credential),
        )
        .await
        .map_err(write_error)
    }

    async fn verify_supplied_secret(
        &self,
        input: &AccountMutation,
    ) -> Result<(), ProviderAccountError> {
        input.validate(self.owner)?;
        if let Some(credential) = input.credential.as_ref()
            && self
                .adapter
                .is_some_and(|adapter| adapter.verify_on_write())
        {
            self.verify_candidate(ImportAccount {
                public: input.public.clone(),
                credential: credential.clone(),
            })
            .await?;
        }
        Ok(())
    }

    /// The post-cutover administrative upsert. ProviderHand-local CAS protects
    /// immutable account identity, revisions, secrets and transport changes.
    pub async fn upsert(
        &self,
        mut input: AccountMutation,
    ) -> Result<AccountPublic, ProviderAccountError> {
        self.verify_supplied_secret(&input).await?;
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        // Serialize owner state before checking cross-column alias/id collision.
        ensure_unique_selector(&mut tx, &input.public).await?;
        match locked_account(&mut tx, &input.public.id).await? {
            Some(row) => self.update_existing_in_tx(&mut tx, &mut input, row).await?,
            None => self.insert_new_in_tx(&mut tx, &mut input).await?,
        }
        tx.commit().await?;
        Ok(input.public)
    }

    async fn persist_revocation(
        tx: &mut Transaction<'_, Postgres>,
        public: &AccountPublic,
        expected_revision: i64,
    ) -> Result<(), ProviderAccountError> {
        let updated = sqlx::query(
            "UPDATE owner_accounts SET revision=$1,enabled=FALSE,public_json=$2 WHERE id=$3 AND revision=$4",
        )
        .bind(public.revision)
        .bind(serde_json::to_string(public).map_err(|_| ProviderAccountError::Storage)?)
        .bind(&public.id)
        .bind(expected_revision)
        .execute(&mut **tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(ProviderAccountError::Conflict);
        }
        Ok(())
    }

    /// Revocation is an owner-committed CAS. Even a stale or concurrently
    /// replayed mutation cannot re-enable a disabled account.
    pub async fn revoke(
        &self,
        id: &str,
        expected_revision: i64,
    ) -> Result<AccountPublic, ProviderAccountError> {
        if expected_revision < 1 {
            return Err(ProviderAccountError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        let row = locked_account(&mut tx, id)
            .await?
            .ok_or(ProviderAccountError::Unavailable)?;
        if row.revision != expected_revision {
            return Err(ProviderAccountError::Conflict);
        }
        let mut public = row.public(self.owner)?;
        public.enabled = false;
        public.revision += 1;
        public.updated_at = chrono::Utc::now().to_rfc3339();
        Self::persist_revocation(&mut tx, &public, expected_revision).await?;
        tx.commit().await?;
        Ok(public)
    }
}
