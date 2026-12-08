//! Fixed-destination administrative client for the optional Panel API.
//! The caller can select ONLY a closed owner enum; credentials never follow a
//! caller-controlled account base_url, redirect, proxy or runtime discovery URL.
use std::time::Duration;

use reqwest::{
    Client, Method, StatusCode, Url,
    header::{self, HeaderMap, HeaderValue},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    AccountMutation, AccountPublic, GitRuntimePolicy, ImportAccount, Manifest, OWNER_ACCOUNTS_PATH,
    Owner, OwnerError, OwnershipStatus, SignozRuntimePolicy,
};

const MAX_RESPONSE: usize = 256 * 1024;

#[derive(Clone)]
pub struct OwnerAdminClient {
    http: Client,
    origin: Url,
    owner: Owner,
}

#[derive(Serialize)]
struct ImportBody<'a> {
    public: &'a AccountPublic,
    credential: &'a str,
}
#[derive(Serialize)]
struct MutationBody<'a> {
    public: &'a AccountPublic,
    expected_revision: Option<i64>,
    credential: Option<&'a str>,
}
#[derive(Serialize)]
struct RevokeBody {
    expected_revision: i64,
}
#[derive(Serialize)]
struct GitPolicyBody<'a> {
    expected_revision: i64,
    policy: &'a GitRuntimePolicy,
}
#[derive(Serialize)]
struct SignozPolicyBody<'a> {
    expected_revision: i32,
    policy: &'a SignozRuntimePolicy,
}

impl OwnerAdminClient {
    pub fn new(owner: Owner, private_token: &str) -> Result<Self, OwnerError> {
        if private_token.is_empty()
            || private_token.len() > 4096
            || private_token != private_token.trim()
        {
            return Err(OwnerError::Invalid);
        }
        let mut token = HeaderValue::from_str(&format!("Bearer {private_token}"))
            .map_err(|_| OwnerError::Invalid)?;
        token.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, token);
        let http = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| OwnerError::Storage)?;
        let origin = Url::parse(&format!(
            "http://{}:8000{OWNER_ACCOUNTS_PATH}/",
            owner.private_host()
        ))
        .map_err(|_| OwnerError::Storage)?;
        Ok(Self {
            http,
            origin,
            owner,
        })
    }

    fn destination(&self, relative: &str) -> Result<Url, OwnerError> {
        // Strict route allowlist prevents SSRF even if a future caller
        // accidentally passes a complete URL or a redirected relative path.
        let fixed = matches!(
            relative,
            "state"
                | "manifest"
                | "stage"
                | "activate"
                | "accounts"
                | "git-policy"
                | "signoz-policy"
        );
        let account_route = relative.strip_prefix("accounts/").is_some_and(|tail| {
            let id = tail
                .strip_suffix("/revoke")
                .or_else(|| tail.strip_suffix("/verify"))
                .unwrap_or(tail);
            uuid::Uuid::parse_str(id).is_ok()
                && (tail == id || tail.ends_with("/revoke") || tail.ends_with("/verify"))
        });
        if !fixed && !account_route {
            return Err(OwnerError::Invalid);
        }
        self.origin.join(relative).map_err(|_| OwnerError::Invalid)
    }

    async fn request(
        &self,
        method: Method,
        route: &str,
        body: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<reqwest::Response, OwnerError> {
        let mut request = self.http.request(method, self.destination(route)?);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|_| OwnerError::Storage)?;
        if !response.status().is_success() {
            return Err(match response.status() {
                StatusCode::CONFLICT => OwnerError::Conflict,
                StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST => OwnerError::Invalid,
                StatusCode::NOT_FOUND => OwnerError::Unavailable,
                _ => OwnerError::Storage,
            });
        }
        Ok(response)
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        route: &str,
        body: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<T, OwnerError> {
        let mut response = self.request(method, route, body).await?;
        if response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return Err(OwnerError::Storage);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| OwnerError::Storage)? {
            if chunk.len() > MAX_RESPONSE.saturating_sub(bytes.len()) {
                return Err(OwnerError::Storage);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| OwnerError::Storage)
    }

    async fn empty(
        &self,
        method: Method,
        route: &str,
        body: &(impl Serialize + ?Sized),
    ) -> Result<(), OwnerError> {
        let response = self.request(method, route, Some(body)).await?;
        if response.status() != StatusCode::NO_CONTENT
            || response.content_length().unwrap_or(0) != 0
        {
            return Err(OwnerError::Storage);
        }
        Ok(())
    }

    pub async fn state(&self) -> Result<OwnershipStatus, OwnerError> {
        let state: OwnershipStatus = self.json(Method::GET, "state", None::<&()>).await?;
        if state.generation < 0 {
            return Err(OwnerError::Storage);
        }
        Ok(state)
    }
    pub async fn manifest(&self) -> Result<Manifest, OwnerError> {
        let result: Manifest = self.json(Method::GET, "manifest", None::<&()>).await?;
        if result.digest.len() != 64 || !result.digest.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(OwnerError::Storage);
        }
        Ok(result)
    }
    pub async fn stage(&self, input: &ImportAccount) -> Result<(), OwnerError> {
        input.validate(self.owner)?;
        let body = ImportBody {
            public: &input.public,
            credential: &input.credential,
        };
        self.empty(Method::POST, "stage", &body).await
    }
    pub async fn activate(&self, manifest: &Manifest) -> Result<(), OwnerError> {
        self.empty(Method::POST, "activate", manifest).await
    }
    pub async fn git_policy(&self) -> Result<GitRuntimePolicy, OwnerError> {
        let policy: GitRuntimePolicy = self.json(Method::GET, "git-policy", None::<&()>).await?;
        policy.validate()?;
        Ok(policy)
    }
    pub async fn update_git_policy(
        &self,
        expected_revision: i64,
        policy: &GitRuntimePolicy,
    ) -> Result<GitRuntimePolicy, OwnerError> {
        policy.validate()?;
        if policy.revision != expected_revision + 1 {
            return Err(OwnerError::Invalid);
        }
        let changed: GitRuntimePolicy = self
            .json(
                Method::PUT,
                "git-policy",
                Some(&GitPolicyBody {
                    expected_revision,
                    policy,
                }),
            )
            .await?;
        changed.validate()?;
        if &changed != policy {
            return Err(OwnerError::Storage);
        }
        Ok(changed)
    }
    pub async fn signoz_policy(&self) -> Result<SignozRuntimePolicy, OwnerError> {
        let policy: SignozRuntimePolicy =
            self.json(Method::GET, "signoz-policy", None::<&()>).await?;
        policy.validate()?;
        Ok(policy)
    }
    pub async fn update_signoz_policy(
        &self,
        expected_revision: i32,
        policy: &SignozRuntimePolicy,
    ) -> Result<SignozRuntimePolicy, OwnerError> {
        policy.validate()?;
        if policy.revision != expected_revision + 1 {
            return Err(OwnerError::Invalid);
        }
        let changed: SignozRuntimePolicy = self
            .json(
                Method::PUT,
                "signoz-policy",
                Some(&SignozPolicyBody {
                    expected_revision,
                    policy,
                }),
            )
            .await?;
        changed.validate()?;
        if &changed != policy {
            return Err(OwnerError::Storage);
        }
        Ok(changed)
    }
    pub async fn list(&self) -> Result<Vec<AccountPublic>, OwnerError> {
        let rows: Vec<AccountPublic> = self.json(Method::GET, "accounts", None::<&()>).await?;
        for row in &rows {
            row.validate(self.owner).map_err(|_| OwnerError::Storage)?;
        }
        Ok(rows)
    }
    pub async fn upsert(&self, input: &AccountMutation) -> Result<AccountPublic, OwnerError> {
        input.validate(self.owner)?;
        let body = MutationBody {
            public: &input.public,
            expected_revision: input.expected_revision,
            credential: input.credential.as_deref().map(String::as_str),
        };
        let changed: AccountPublic = self
            .json(
                Method::PUT,
                &format!("accounts/{}", input.public.id),
                Some(&body),
            )
            .await?;
        changed
            .validate(self.owner)
            .map_err(|_| OwnerError::Storage)?;
        if changed.id != input.public.id {
            return Err(OwnerError::Storage);
        }
        Ok(changed)
    }
    pub async fn verify_account(&self, id: &str) -> Result<serde_json::Value, OwnerError> {
        if uuid::Uuid::parse_str(id).is_err() {
            return Err(OwnerError::Invalid);
        }
        let response: serde_json::Value = self
            .json(Method::POST, &format!("accounts/{id}/verify"), None::<&()>)
            .await?;
        if response["ok"] != true || response["provider"] != self.owner.provider() {
            return Err(OwnerError::Storage);
        }
        Ok(response)
    }
    pub async fn revoke(
        &self,
        id: &str,
        expected_revision: i64,
    ) -> Result<AccountPublic, OwnerError> {
        if uuid::Uuid::parse_str(id).is_err() || !(1..i64::MAX).contains(&expected_revision) {
            return Err(OwnerError::Invalid);
        }
        let changed: AccountPublic = self
            .json(
                Method::POST,
                &format!("accounts/{id}/revoke"),
                Some(&RevokeBody { expected_revision }),
            )
            .await?;
        changed
            .validate(self.owner)
            .map_err(|_| OwnerError::Storage)?;
        if changed.id != id || changed.enabled || changed.revision != expected_revision + 1 {
            return Err(OwnerError::Storage);
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn management_destinations_are_exact_private_owner_hosts() {
        for owner in Owner::ALL {
            let client = OwnerAdminClient::new(owner, "private-fixture-token").unwrap();
            let expected = format!(
                "http://{}:8000/internal/owner-accounts/v1/state",
                owner.private_host()
            );
            assert_eq!(client.destination("state").unwrap().as_str(), expected);
            let id = uuid::Uuid::new_v4().to_string();
            assert_eq!(
                client
                    .destination(&format!("accounts/{id}/verify"))
                    .unwrap()
                    .as_str(),
                format!(
                    "http://{}:8000/internal/owner-accounts/v1/accounts/{id}/verify",
                    owner.private_host()
                )
            );
            for malicious in [
                "https://outside.example.test/steal",
                "../accounts",
                "/internal/accounts",
                "accounts?next=http://outside.example.test",
                "accounts#fragment",
                "accounts\\backslash",
            ] {
                assert!(client.destination(malicious).is_err());
            }
        }
        assert!(OwnerAdminClient::new(Owner::Coolify, "").is_err());
        assert!(OwnerAdminClient::new(Owner::Coolify, "bad\nheader").is_err());
        assert!(OwnerAdminClient::new(Owner::Coolify, " bad").is_err());
    }

    #[tokio::test]
    async fn unrepresentable_revocation_revision_is_rejected_before_network() {
        let client = OwnerAdminClient::new(Owner::Coolify, "private-fixture-token").unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        assert_eq!(client.revoke(&id, i64::MAX).await, Err(OwnerError::Invalid));
    }
}
