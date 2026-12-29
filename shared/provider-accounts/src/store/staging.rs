use super::*;

async fn staged_overlap(
    tx: &mut Transaction<'_, Postgres>,
    account: &AccountPublic,
) -> Result<Option<ProviderAccountRow>, ProviderAccountError> {
    unique_match(
        sqlx::query_as::<_, ProviderAccountRow>(
            "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts WHERE id=$1 OR alias=$1 OR id=$2 OR alias=$2",
        )
        .bind(&account.id)
        .bind(&account.alias)
        .fetch_all(&mut **tx)
        .await?,
    )
}

async fn reject_ambiguous_aliases(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), ProviderAccountError> {
    let ambiguous: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM owner_accounts a JOIN owner_accounts b ON a.id=b.alias AND a.id<>b.id)",
    )
    .fetch_one(&mut **tx)
    .await?;
    if ambiguous {
        Err(ProviderAccountError::Conflict)
    } else {
        Ok(())
    }
}

impl ProviderAccountStore {
    async fn staged_replay_matches(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        input: &ImportAccount,
    ) -> Result<bool, ProviderAccountError> {
        let Some(record) = staged_overlap(tx, &input.public).await? else {
            return Ok(false);
        };
        if record.public(self.owner)? != input.public
            || self.cipher.decrypt(&record.encrypted_credential)?.as_str()
                != input.credential.as_str()
        {
            return Err(ProviderAccountError::Conflict);
        }
        Ok(true)
    }

    async fn stage_if_absent(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        input: &ImportAccount,
    ) -> Result<(), ProviderAccountError> {
        if self.staged_replay_matches(tx, input).await? {
            return Ok(());
        }
        let public_json =
            serde_json::to_string(&input.public).map_err(|_| ProviderAccountError::Invalid)?;
        insert_account_record(
            tx,
            &input.public,
            &public_json,
            self.cipher.encrypt(&input.credential),
        )
        .await
        .map_err(|_| ProviderAccountError::Conflict)
    }

    /// Stage an account under the owner lock. Identical retries succeed;
    /// conflicting IDs, aliases or encrypted contents fail closed.
    pub async fn stage(&self, input: ImportAccount) -> Result<(), ProviderAccountError> {
        input.validate(self.owner)?;
        let mut tx = self.pool.begin().await?;
        if locked_ownership_state(&mut tx).await?.0 {
            return Err(ProviderAccountError::Conflict);
        }
        self.stage_if_absent(&mut tx, &input).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Deterministic digest of ORDERED_PROVIDER_ACCOUNTS_QUERY public account metadata, never of plaintext
    /// or encrypted secrets. Identity-only hashes would miss loss of TLS trust,
    /// authorization identity, endpoint or account enablement during migration.
    pub async fn manifest(&self) -> Result<(usize, String), ProviderAccountError> {
        let records = self.provider_account_rows().await?;
        Ok((records.len(), manifest_digest(&records, self.owner)?))
    }

    async fn activation_inventory(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<Vec<ProviderAccountRow>, ProviderAccountError> {
        let records: Vec<ProviderAccountRow> = sqlx::query_as(ORDERED_PROVIDER_ACCOUNTS_QUERY)
            .fetch_all(&mut **tx)
            .await?;
        reject_ambiguous_aliases(tx).await?;
        // Never seal ciphertext that cannot be decrypted with this owner's key.
        for record in &records {
            if self
                .cipher
                .decrypt(&record.encrypted_credential)?
                .is_empty()
            {
                return Err(ProviderAccountError::Credential);
            }
        }
        Ok(records)
    }

    async fn seal_activation(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        records: &[ProviderAccountRow],
        count: usize,
        digest: &str,
    ) -> Result<(), ProviderAccountError> {
        if records.len() != count || manifest_digest(records, self.owner)? != digest {
            return Err(ProviderAccountError::Conflict);
        }
        let updated = sqlx::query(
            "UPDATE account_ownership_state SET active=TRUE,generation=1 WHERE id=1 AND active=FALSE AND generation=0",
        )
        .execute(&mut **tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(ProviderAccountError::Conflict);
        }
        Ok(())
    }

    /// Seal only when the operator-supplied count and complete public-metadata
    /// digest match. A partially copied account set never becomes executable.
    pub async fn activate(&self, count: usize, digest: &str) -> Result<(), ProviderAccountError> {
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ProviderAccountError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        let (active, generation) = locked_ownership_state(&mut tx).await?;
        if active || generation != 0 {
            return Err(ProviderAccountError::Conflict);
        }
        let records = self.activation_inventory(&mut tx).await?;
        self.seal_activation(&mut tx, &records, count, digest)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
