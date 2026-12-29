//! Legacy SQL account writes. Hand-owned accounts never enter these tables.
use super::*;

impl Accounts {
    async fn insert_github(&self, account: &Account, encrypted: &str) -> Result<(), AccountError> {
        let (name, email) = commit_fields(account);
        execute!(
            &self.db,
            "INSERT INTO github_accounts (id,alias,auth_type,app_id,enabled,encrypted_credential,created_at,updated_at,commit_name,commit_email) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            &account.id,
            &account.alias,
            account.auth_type.as_str(),
            &account.external_id,
            account.enabled,
            encrypted,
            account.created_at,
            account.updated_at,
            name,
            email
        )?;
        Ok(())
    }

    async fn insert_gitlab(&self, account: &Account, encrypted: &str) -> Result<(), AccountError> {
        let (name, email) = commit_fields(account);
        execute!(
            &self.db,
            "INSERT INTO gitlab_accounts (id,alias,auth_type,base_url,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at,commit_name,commit_email) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
            &account.id,
            &account.alias,
            account.auth_type.as_str(),
            &account.base_url,
            account.verify_tls,
            &account.ca_cert_pem,
            account.enabled,
            encrypted,
            account.created_at,
            account.updated_at,
            name,
            email
        )?;
        Ok(())
    }

    async fn insert_external(
        &self,
        account: &Account,
        encrypted: &str,
    ) -> Result<(), AccountError> {
        let sql = insert_external_sql(account.provider);
        execute!(
            &self.db,
            sql,
            &account.id,
            &account.alias,
            account.auth_type.as_str(),
            &account.base_url,
            account.verify_tls,
            &account.ca_cert_pem,
            account.enabled,
            encrypted,
            account.created_at,
            account.updated_at
        )?;
        Ok(())
    }

    async fn persist_create(&self, account: &Account, encrypted: &str) -> Result<(), AccountError> {
        match account.provider {
            Provider::Github => self.insert_github(account, encrypted).await,
            Provider::Gitlab => self.insert_gitlab(account, encrypted).await,
            Provider::Waylane => Err(AccountError::Storage),
            Provider::Signoz | Provider::Coolify | Provider::Grafana => {
                self.insert_external(account, encrypted).await
            }
        }
    }

    pub async fn create(&self, payload: AccountPayload) -> Result<AccountPublic, AccountError> {
        let now = now();
        let (account, secret) = Account::normalize(payload, Uuid::new_v4().to_string(), now, now)?;
        if secret.trim().is_empty() {
            return Err(AccountError::Invalid("credential is required"));
        }
        let encrypted = self.cipher.encrypt(secret.trim());
        self.persist_create(&account, &encrypted).await?;
        Ok(account.public())
    }

    async fn update_github_row(&self, write: &AccountUpdateWrite<'_>) -> Result<u64, AccountError> {
        let account = write.account;
        execute!(
            &self.db,
            "UPDATE github_accounts SET alias=$1,auth_type=$2,app_id=$3,enabled=$4,encrypted_credential=COALESCE($5,encrypted_credential),updated_at=$6,commit_name=$9,commit_email=$10 WHERE id=$7 AND CAST(updated_at AS TEXT)=$8",
            &account.alias,
            account.auth_type.as_str(),
            &account.external_id,
            account.enabled,
            write.encrypted,
            account.updated_at,
            &account.id,
            write.prior_text,
            write.commit_name,
            write.commit_email
        )
    }

    async fn update_gitlab_row(&self, write: &AccountUpdateWrite<'_>) -> Result<u64, AccountError> {
        let account = write.account;
        execute!(
            &self.db,
            "UPDATE gitlab_accounts SET alias=$1,auth_type=$2,base_url=$3,verify_tls=$4,ca_cert_pem=$5,enabled=$6,encrypted_credential=COALESCE($7,encrypted_credential),updated_at=$8,commit_name=$11,commit_email=$12 WHERE id=$9 AND CAST(updated_at AS TEXT)=$10",
            &account.alias,
            account.auth_type.as_str(),
            &account.base_url,
            account.verify_tls,
            &account.ca_cert_pem,
            account.enabled,
            write.encrypted,
            account.updated_at,
            &account.id,
            write.prior_text,
            write.commit_name,
            write.commit_email
        )
    }

    async fn update_external_row(
        &self,
        provider: Provider,
        write: &AccountUpdateWrite<'_>,
    ) -> Result<u64, AccountError> {
        let account = write.account;
        let sql = update_external_sql(provider);
        execute!(
            &self.db,
            sql,
            &account.alias,
            account.auth_type.as_str(),
            &account.base_url,
            account.verify_tls,
            &account.ca_cert_pem,
            account.enabled,
            write.encrypted,
            account.updated_at,
            &account.id,
            write.prior_text
        )
    }

    async fn persist_update(
        &self,
        provider: Provider,
        write: &AccountUpdateWrite<'_>,
    ) -> Result<(), AccountError> {
        let changed = match provider {
            Provider::Github => self.update_github_row(write).await?,
            Provider::Gitlab => self.update_gitlab_row(write).await?,
            Provider::Waylane => return Err(AccountError::Storage),
            Provider::Signoz | Provider::Coolify | Provider::Grafana => {
                self.update_external_row(provider, write).await?
            }
        };
        if changed != 1 {
            return Err(AccountError::Conflict);
        }
        Ok(())
    }

    pub async fn update(
        &self,
        provider: Provider,
        selector: &str,
        payload: AccountPayload,
        expected: Option<NaiveDateTime>,
    ) -> Result<AccountPublic, AccountError> {
        if payload.provider != provider {
            return Err(AccountError::Invalid("provider cannot be changed"));
        }
        let prior = self.get(provider, selector, AccountVisibility::All).await?;
        if expected.is_some_and(|value| value != prior.account.updated_at) {
            return Err(AccountError::Conflict);
        }
        let (account, secret) = normalize_account_update(payload, &prior)?;
        let encrypted = (!secret.trim().is_empty()).then(|| self.cipher.encrypt(secret.trim()));
        let write = AccountUpdateWrite::new(&account, &prior.updated_text, encrypted.as_deref());
        self.persist_update(provider, &write).await?;
        Ok(account.public())
    }
    async fn existing_authenticated_github(&self) -> Result<Option<Stored>, AccountError> {
        let existing = match self
            .get(Provider::Github, "authenticated", AccountVisibility::All)
            .await
        {
            Ok(value) => Some(value),
            Err(AccountError::NotFound) => None,
            Err(error) => return Err(error),
        };
        if existing
            .as_ref()
            .is_some_and(|s| s.account.auth_type != AuthType::GithubToken)
        {
            return Err(AccountError::Conflict);
        }
        Ok(existing)
    }

    pub async fn sync_authenticated_github(
        &self,
        token: Zeroizing<String>,
    ) -> Result<AccountPublic, AccountError> {
        if token.trim().is_empty() {
            return Err(AccountError::Invalid("credential is required"));
        }
        let existing = self.existing_authenticated_github().await?;
        let payload = AccountPayload::authenticated_github(token);
        match existing {
            Some(value) => {
                self.update(
                    Provider::Github,
                    &value.account.id,
                    payload,
                    Some(value.account.updated_at),
                )
                .await
            }
            None => self.create(payload).await,
        }
    }

    pub async fn delete(&self, provider: Provider, selector: &str) -> Result<String, AccountError> {
        let prior = self.get(provider, selector, AccountVisibility::All).await?;
        let sql = if provider == Provider::Github {
            "DELETE FROM github_accounts WHERE id=$1 AND CAST(updated_at AS TEXT)=$2"
        } else {
            external_sql!(
                provider,
                "DELETE FROM ",
                " WHERE id=$1 AND CAST(updated_at AS TEXT)=$2"
            )
        };
        let count = execute!(&self.db, sql, &prior.account.id, &prior.updated_text)?;
        if count != 1 {
            return Err(AccountError::Conflict);
        }
        Ok(prior.account.id)
    }
}
