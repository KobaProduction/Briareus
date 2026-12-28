//! Runtime-only Chrome connection history in the existing node Valkey.
//! This is NOT a source of authorization: PostgreSQL owns the one-shot
//! operator arm. Valkey records that a connection may have created a Chrome
//! group; it deliberately does not pretend to resume an MCP transport.
use std::{env, time::Duration};
use thiserror::Error;
use tokio::time::timeout;
use url::Url;

#[derive(Clone)]
pub struct ValkeyState {
    client: redis::Client,
    prefix: String,
}

#[derive(Debug, Error)]
pub enum StateError {
    #[error("Playwright Valkey connection history is unavailable; new Chrome approval is blocked")]
    Unavailable,
    #[error("invalid existing Valkey configuration for Playwright runtime state")]
    Configuration,
}

fn env_setting(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_owned())
}

fn valid_segment(value: &str, allowed: &[u8]) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || allowed.contains(&byte))
}

fn canonical_valkey_url(raw: &str) -> Result<Url, StateError> {
    let url = Url::parse(raw).map_err(|_| StateError::Configuration)?;
    if url.scheme() != "redis"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/0"
    {
        return Err(StateError::Configuration);
    }
    Ok(url)
}

struct RuntimeCredentials {
    username: String,
    password: String,
    namespace: String,
    environment: String,
}

impl RuntimeCredentials {
    fn valid(&self) -> bool {
        valid_segment(&self.username, b"_-")
            && !self.password.is_empty()
            && self.namespace.len() <= 64
            && valid_segment(&self.namespace, b"_-:")
            && self.environment.len() <= 63
            && valid_segment(&self.environment, b"_-.")
    }

    fn from_env() -> Result<Self, StateError> {
        let config = Self {
            username: env_setting("VALKEY_USERNAME", "default"),
            password: env_setting("VALKEY_PASSWORD", ""),
            namespace: env_setting("VALKEY_NAMESPACE", "briareus:v1"),
            environment: env_setting("DEPLOYMENT_ENVIRONMENT", ""),
        };
        config
            .valid()
            .then_some(config)
            .ok_or(StateError::Configuration)
    }

    fn authenticate(&self, url: &mut Url) -> Result<(), StateError> {
        url.set_username(&self.username)
            .map_err(|_| StateError::Configuration)?;
        url.set_password(Some(&self.password))
            .map_err(|_| StateError::Configuration)
    }

    fn prefix(&self) -> String {
        format!(
            "{}:playwright:{}:connection:",
            self.namespace, self.environment
        )
    }
}

fn valid_session_event(kind: &str, revision: i32, id: Option<&str>) -> bool {
    matches!(
        kind,
        "created" | "updated" | "deleted" | "policy" | "admission" | "connection"
    ) && revision >= 1
        && id.is_none_or(|id| {
            id.starts_with("bs_")
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

impl ValkeyState {
    pub fn from_env() -> Result<Self, StateError> {
        let mut url = canonical_valkey_url(&env_setting("VALKEY_URL", "redis://valkey:6379/0"))?;
        let credentials = RuntimeCredentials::from_env()?;
        credentials.authenticate(&mut url)?;
        let client = redis::Client::open(url.as_str()).map_err(|_| StateError::Configuration)?;
        Ok(Self {
            client,
            prefix: credentials.prefix(),
        })
    }

    #[cfg(test)]
    pub(crate) fn test_client(client: redis::Client, namespace: &str) -> Self {
        Self {
            client,
            prefix: format!("{namespace}:playwright:test:connection:"),
        }
    }

    /// One Hand-owned invalidation channel, subscribed to directly by Control Panel API.
    /// Gateway remains the authenticated websocket proxy; no Panel is needed for MCP calls.
    pub fn session_events_channel(&self) -> String {
        format!(
            "{}sessions:events",
            self.prefix.trim_end_matches("connection:")
        )
    }

    pub async fn session_changes(&self) -> Result<redis::aio::PubSub, StateError> {
        timeout(Duration::from_secs(4), async {
            let mut sub = self.client.get_async_pubsub().await?;
            sub.subscribe(self.session_events_channel()).await?;
            Ok::<_, redis::RedisError>(sub)
        })
        .await
        .map_err(|_| StateError::Unavailable)?
        .map_err(|_| StateError::Unavailable)
    }

    async fn publish_payload(&self, payload: serde_json::Value) -> Result<(), StateError> {
        timeout(Duration::from_secs(2), async {
            let mut connection = self.client.get_multiplexed_async_connection().await?;
            let _: i64 = redis::cmd("PUBLISH")
                .arg(self.session_events_channel())
                .arg(payload.to_string())
                .query_async(&mut connection)
                .await?;
            Ok::<_, redis::RedisError>(())
        })
        .await
        .map_err(|_| StateError::Unavailable)?
        .map_err(|_| StateError::Unavailable)
    }

    async fn insert_challenge(&self, key: String, encoded: String) -> Result<bool, StateError> {
        timeout(Duration::from_secs(2), async {
            let mut connection = self.client.get_multiplexed_async_connection().await?;
            let set: Option<String> = redis::cmd("SET")
                .arg(key)
                .arg(encoded)
                .arg("EX")
                .arg(300)
                .arg("NX")
                .query_async(&mut connection)
                .await?;
            Ok::<_, redis::RedisError>(set.is_some())
        })
        .await
        .map_err(|_| StateError::Unavailable)?
        .map_err(|_| StateError::Unavailable)
    }

    pub async fn publish_session_change(
        &self,
        kind: &'static str,
        revision: i32,
        session_id: Option<&str>,
    ) -> Result<(), StateError> {
        if !valid_session_event(kind, revision, session_id) {
            return Err(StateError::Configuration);
        }
        let payload = serde_json::json!({
            "version":1,"kind":kind,"revision":revision,"session_id":session_id,
        });
        self.publish_payload(payload).await
    }

    /// An opaque consent challenge, scoped to this node and the exact MCP create arguments.
    /// A replayed or forged response cannot consume another request's permission.
    fn challenge_key(&self, nonce: &str) -> Result<String, StateError> {
        if !nonce.starts_with("consent_")
            || nonce.len() != 40
            || !nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(StateError::Configuration);
        }
        Ok(format!("{}challenge:{nonce}", self.prefix))
    }

    pub async fn issue_creation_challenge(
        &self,
        arguments: &serde_json::Value,
    ) -> Result<String, StateError> {
        let encoded = arguments.to_string();
        if encoded.len() > 4096 {
            return Err(StateError::Configuration);
        }
        let nonce = format!("consent_{}", uuid::Uuid::new_v4().simple());
        let key = self.challenge_key(&nonce)?;
        self.insert_challenge(key, encoded)
            .await?
            .then_some(nonce)
            .ok_or(StateError::Unavailable)
    }

    /// Atomically consume once, including declines and invalid client responses.
    pub async fn consume_creation_challenge(
        &self,
        nonce: &str,
        arguments: &serde_json::Value,
    ) -> Result<bool, StateError> {
        let key = self.challenge_key(nonce)?;
        let expected = arguments.to_string();
        timeout(Duration::from_secs(2), async {
            let mut connection = self.client.get_multiplexed_async_connection().await?;
            redis::cmd("GETDEL")
                .arg(key)
                .query_async::<Option<String>>(&mut connection)
                .await
        })
        .await
        .map_err(|_| StateError::Unavailable)?
        .map_err(|_| StateError::Unavailable)
        .map(|value| value.as_deref() == Some(expected.as_str()))
    }

    fn key(&self, id: &str) -> Result<String, StateError> {
        if id.len() > 64
            || id.is_empty()
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(StateError::Configuration);
        }
        Ok(format!("{}{id}", self.prefix))
    }

    /// A marker has no expiry: it must survive a Hand restart. Valkey is
    /// memory-backed on V1; losing the Valkey server cannot make an *unarmed*
    /// PostgreSQL session eligible for another connection.
    pub async fn attempted(&self, id: &str) -> Result<bool, StateError> {
        let key = self.key(id)?;
        timeout(Duration::from_secs(3), async {
            let mut connection = self.client.get_multiplexed_async_connection().await?;
            let marker: Option<String> = redis::cmd("GET")
                .arg(key)
                .query_async(&mut connection)
                .await?;
            Ok::<_, redis::RedisError>(marker.is_some())
        })
        .await
        .map_err(|_| StateError::Unavailable)?
        .map_err(|_| StateError::Unavailable)
    }

    /// Atomically reserve the legacy bootstrap across overlapping Hand replicas.
    /// Only the first new caller is allowed to contact Chrome. Operator-armed
    /// named sessions use the PostgreSQL CAS token instead.
    pub async fn reserve_initial_attempt(&self, id: &str) -> Result<bool, StateError> {
        let key = self.key(id)?;
        timeout(Duration::from_secs(3), async {
            let mut connection = self.client.get_multiplexed_async_connection().await?;
            let result: Option<String> = redis::cmd("SET")
                .arg(key)
                .arg("attempted")
                .arg("NX")
                .query_async(&mut connection)
                .await?;
            Ok::<_, redis::RedisError>(result.is_some())
        })
        .await
        .map_err(|_| StateError::Unavailable)?
        .map_err(|_| StateError::Unavailable)
    }

    /// Commit the possible upstream initialization before doing any network
    /// work with Chrome. A failed initialization still leaves this evidence.
    pub async fn mark_attempt(&self, id: &str) -> Result<(), StateError> {
        let key = self.key(id)?;
        timeout(Duration::from_secs(3), async {
            let mut connection = self.client.get_multiplexed_async_connection().await?;
            let _: () = redis::cmd("SET")
                .arg(key)
                .arg("attempted")
                .query_async(&mut connection)
                .await?;
            Ok::<_, redis::RedisError>(())
        })
        .await
        .map_err(|_| StateError::Unavailable)?
        .map_err(|_| StateError::Unavailable)
    }
}

#[cfg(test)]
mod tests;
