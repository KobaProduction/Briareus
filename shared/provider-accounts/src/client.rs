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
    AccountMutation, AccountPublic, GitRuntimePolicy, ImportAccount, Manifest,
    PROVIDER_ACCOUNT_ADMIN_PATH, ProviderAccountActivationStatus, ProviderAccountError,
    ProviderHand, SignozRuntimePolicy, http_body::bounded_bytes,
};

const MAX_RESPONSE: usize = 256 * 1024;

#[derive(Clone)]
pub struct ProviderAccountAdminClient {
    http: Client,
    origin: Url,
    owner: ProviderHand,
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

/// A private bearer is never logged and must be representable as one header.
fn private_authorization(private_token: &str) -> Result<HeaderMap, ProviderAccountError> {
    if private_token.is_empty()
        || private_token.len() > 4096
        || private_token != private_token.trim()
    {
        return Err(ProviderAccountError::Invalid);
    }
    let mut token = HeaderValue::from_str(&format!("Bearer {private_token}"))
        .map_err(|_| ProviderAccountError::Invalid)?;
    token.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, token);
    Ok(headers)
}

fn allowed_account_route(route: &str) -> bool {
    let Some(tail) = route.strip_prefix("accounts/") else {
        return false;
    };
    let (id, suffix) = tail.split_once('/').unwrap_or((tail, ""));
    uuid::Uuid::parse_str(id).is_ok()
        && (matches!(suffix, "" | "revoke" | "verify") || valid_policy(suffix))
}

fn valid_policy(suffix: &str) -> bool {
    suffix.strip_suffix("-policy").is_some_and(|name| {
        (1..=54).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    })
}

fn allowed_management_route(route: &str) -> bool {
    matches!(
        route,
        "verify-candidate"
            | "state"
            | "manifest"
            | "stage"
            | "activate"
            | "accounts"
            | "git-policy"
            | "signoz-policy"
    ) || allowed_account_route(route)
}

fn confirmed_policy_reply<T: PartialEq>(
    received: T,
    expected: &T,
) -> Result<T, ProviderAccountError> {
    if &received != expected {
        return Err(ProviderAccountError::Storage);
    }
    Ok(received)
}

fn confirmed_account_reply(
    owner: ProviderHand,
    id: &str,
    received: AccountPublic,
) -> Result<AccountPublic, ProviderAccountError> {
    received
        .validate(owner)
        .map_err(|_| ProviderAccountError::Storage)?;
    if received.id != id {
        return Err(ProviderAccountError::Storage);
    }
    Ok(received)
}
/// Administrative HTTP status is translated without exposing upstream bodies.
fn provider_admin_http_error(status: StatusCode) -> ProviderAccountError {
    match status {
        StatusCode::CONFLICT => ProviderAccountError::Conflict,
        StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST => ProviderAccountError::Invalid,
        StatusCode::NOT_FOUND => ProviderAccountError::Unavailable,
        _ => ProviderAccountError::Storage,
    }
}
impl ProviderAccountAdminClient {
    pub fn new(owner: ProviderHand, private_token: &str) -> Result<Self, ProviderAccountError> {
        let http = Client::builder()
            .default_headers(private_authorization(private_token)?)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| ProviderAccountError::Storage)?;
        let origin = Url::parse(&format!(
            "http://{}:8000{PROVIDER_ACCOUNT_ADMIN_PATH}/",
            owner.private_host()
        ))
        .map_err(|_| ProviderAccountError::Storage)?;
        Ok(Self {
            http,
            origin,
            owner,
        })
    }

    fn destination(&self, relative: &str) -> Result<Url, ProviderAccountError> {
        // The allowlist rejects caller-controlled origins, redirects and paths.
        if !allowed_management_route(relative) {
            return Err(ProviderAccountError::Invalid);
        }
        self.origin
            .join(relative)
            .map_err(|_| ProviderAccountError::Invalid)
    }

    async fn request(
        &self,
        method: Method,
        route: &str,
        body: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<reqwest::Response, ProviderAccountError> {
        let mut request = self.http.request(method, self.destination(route)?);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|_| ProviderAccountError::Storage)?;
        if !response.status().is_success() {
            return Err(provider_admin_http_error(response.status()));
        }
        Ok(response)
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        route: &str,
        body: Option<&(impl Serialize + ?Sized)>,
    ) -> Result<T, ProviderAccountError> {
        let response = self.request(method, route, body).await?;
        let bytes = bounded_bytes(response, MAX_RESPONSE).await?;
        serde_json::from_slice(&bytes).map_err(|_| ProviderAccountError::Storage)
    }

    async fn empty(
        &self,
        method: Method,
        route: &str,
        body: &(impl Serialize + ?Sized),
    ) -> Result<(), ProviderAccountError> {
        let response = self.request(method, route, Some(body)).await?;
        if response.status() != StatusCode::NO_CONTENT
            || response.content_length().unwrap_or(0) != 0
        {
            return Err(ProviderAccountError::Storage);
        }
        Ok(())
    }

    pub async fn state(&self) -> Result<ProviderAccountActivationStatus, ProviderAccountError> {
        let state: ProviderAccountActivationStatus =
            self.json(Method::GET, "state", None::<&()>).await?;
        if state.generation < 0 {
            return Err(ProviderAccountError::Storage);
        }
        Ok(state)
    }
    pub async fn manifest(&self) -> Result<Manifest, ProviderAccountError> {
        let result: Manifest = self.json(Method::GET, "manifest", None::<&()>).await?;
        if result.digest.len() != 64 || !result.digest.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(ProviderAccountError::Storage);
        }
        Ok(result)
    }
    pub async fn stage(&self, input: &ImportAccount) -> Result<(), ProviderAccountError> {
        input.validate(self.owner)?;
        let body = ImportBody {
            public: &input.public,
            credential: &input.credential,
        };
        self.empty(Method::POST, "stage", &body).await
    }
    pub async fn activate(&self, manifest: &Manifest) -> Result<(), ProviderAccountError> {
        self.empty(Method::POST, "activate", manifest).await
    }
    pub async fn git_policy(&self) -> Result<GitRuntimePolicy, ProviderAccountError> {
        let policy: GitRuntimePolicy = self.json(Method::GET, "git-policy", None::<&()>).await?;
        policy.validate()?;
        Ok(policy)
    }
    pub async fn update_git_policy(
        &self,
        expected_revision: i64,
        policy: &GitRuntimePolicy,
    ) -> Result<GitRuntimePolicy, ProviderAccountError> {
        policy.validate()?;
        if expected_revision.checked_add(1) != Some(policy.revision) {
            return Err(ProviderAccountError::Invalid);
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
        confirmed_policy_reply(changed, policy)
    }
    pub async fn signoz_policy(&self) -> Result<SignozRuntimePolicy, ProviderAccountError> {
        let policy: SignozRuntimePolicy =
            self.json(Method::GET, "signoz-policy", None::<&()>).await?;
        policy.validate()?;
        Ok(policy)
    }
    pub async fn update_signoz_policy(
        &self,
        expected_revision: i32,
        policy: &SignozRuntimePolicy,
    ) -> Result<SignozRuntimePolicy, ProviderAccountError> {
        policy.validate()?;
        if expected_revision.checked_add(1) != Some(policy.revision) {
            return Err(ProviderAccountError::Invalid);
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
        confirmed_policy_reply(changed, policy)
    }
    fn policy_route(&self, id: &str, policy: &str) -> Result<String, ProviderAccountError> {
        if policy != format!("{}-policy", self.owner.provider())
            || uuid::Uuid::parse_str(id).is_err()
        {
            return Err(ProviderAccountError::Invalid);
        }
        Ok(format!("accounts/{id}/{policy}"))
    }

    pub async fn get_policy<T: DeserializeOwned>(
        &self,
        id: &str,
        policy: &str,
    ) -> Result<T, ProviderAccountError> {
        self.json(Method::GET, &self.policy_route(id, policy)?, None::<&()>)
            .await
    }

    pub async fn update_policy<T: Serialize, R: DeserializeOwned>(
        &self,
        id: &str,
        policy: &str,
        input: &T,
    ) -> Result<R, ProviderAccountError> {
        self.json(Method::PUT, &self.policy_route(id, policy)?, Some(input))
            .await
    }

    pub async fn verify_candidate(
        &self,
        input: &AccountMutation,
    ) -> Result<serde_json::Value, ProviderAccountError> {
        input.validate(self.owner)?;
        let body = ImportBody {
            public: &input.public,
            credential: input
                .credential
                .as_deref()
                .ok_or(ProviderAccountError::Credential)?,
        };
        let response: serde_json::Value = self
            .json(Method::POST, "verify-candidate", Some(&body))
            .await?;
        if response["ok"] != true || response["provider"] != self.owner.provider() {
            return Err(ProviderAccountError::Storage);
        }
        Ok(response)
    }

    pub async fn list(&self) -> Result<Vec<AccountPublic>, ProviderAccountError> {
        let rows: Vec<AccountPublic> = self.json(Method::GET, "accounts", None::<&()>).await?;
        for row in &rows {
            row.validate(self.owner)
                .map_err(|_| ProviderAccountError::Storage)?;
        }
        Ok(rows)
    }
    pub async fn upsert(
        &self,
        input: &AccountMutation,
    ) -> Result<AccountPublic, ProviderAccountError> {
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
        confirmed_account_reply(self.owner, &input.public.id, changed)
    }
    pub async fn verify_account(
        &self,
        id: &str,
    ) -> Result<serde_json::Value, ProviderAccountError> {
        if uuid::Uuid::parse_str(id).is_err() {
            return Err(ProviderAccountError::Invalid);
        }
        let response: serde_json::Value = self
            .json(Method::POST, &format!("accounts/{id}/verify"), None::<&()>)
            .await?;
        if response["ok"] != true || response["provider"] != self.owner.provider() {
            return Err(ProviderAccountError::Storage);
        }
        Ok(response)
    }
    pub async fn revoke(
        &self,
        id: &str,
        expected_revision: i64,
    ) -> Result<AccountPublic, ProviderAccountError> {
        if uuid::Uuid::parse_str(id).is_err() || !(1..i64::MAX).contains(&expected_revision) {
            return Err(ProviderAccountError::Invalid);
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
            .map_err(|_| ProviderAccountError::Storage)?;
        if changed.id != id || changed.enabled || changed.revision != expected_revision + 1 {
            return Err(ProviderAccountError::Storage);
        }
        Ok(changed)
    }
}

#[cfg(test)]
#[path = "../tests/unit/client.rs"]
mod tests;
