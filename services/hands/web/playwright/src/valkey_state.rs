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
mod tests {
    use super::*;
    use crate::{
        session_policy::{Configuration, Store},
        sessions::Sessions,
    };
    use std::{collections::HashMap, sync::Arc};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        sync::Mutex,
    };

    fn resp_bulk(value: Option<String>) -> String {
        match value {
            Some(value) => format!("\x24{}\r\n{}\r\n", value.len(), value),
            None => "$-1\r\n".into(),
        }
    }

    async fn fake_resp_field(io: &mut BufReader<tokio::net::TcpStream>) -> Option<String> {
        let mut size = String::new();
        io.read_line(&mut size).await.ok().filter(|n| *n > 0)?;
        let len = size.trim().strip_prefix('$')?.parse::<usize>().ok()?;
        if len > 1024 {
            return None;
        }
        let mut bytes = vec![0; len + 2];
        io.read_exact(&mut bytes).await.ok()?;
        Some(String::from_utf8_lossy(&bytes[..len]).to_string())
    }

    async fn fake_resp_request(io: &mut BufReader<tokio::net::TcpStream>) -> Option<Vec<String>> {
        let mut line = String::new();
        io.read_line(&mut line).await.ok().filter(|n| *n > 0)?;
        let n = line.trim().strip_prefix('*')?.parse::<usize>().ok()?;
        let mut fields = Vec::new();
        for _ in 0..n {
            fields.push(fake_resp_field(io).await?);
        }
        Some(fields)
    }

    async fn fake_resp_set(data: &Mutex<HashMap<String, String>>, fields: &[String]) -> String {
        let mut values = data.lock().await;
        if fields.iter().any(|field| field.eq_ignore_ascii_case("NX"))
            && values.contains_key(&fields[1])
        {
            return "$-1\r\n".into();
        }
        values.insert(fields[1].clone(), fields[2].clone());
        "+OK\r\n".into()
    }

    async fn fake_resp_reply(data: &Mutex<HashMap<String, String>>, fields: &[String]) -> String {
        let command = fields
            .first()
            .map(String::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        match command.as_str() {
            "GET" => resp_bulk(data.lock().await.get(&fields[1]).cloned()),
            "GETDEL" => resp_bulk(data.lock().await.remove(&fields[1])),
            "SET" => fake_resp_set(data, fields).await,
            "PUBLISH" => ":1\r\n".into(),
            "PING" => "+PONG\r\n".into(),
            "AUTH" | "CLIENT" | "SELECT" => "+OK\r\n".into(),
            _ => "-ERR unexpected test command\r\n".into(),
        }
    }

    async fn serve_fake_connection(
        socket: tokio::net::TcpStream,
        data: Arc<Mutex<HashMap<String, String>>>,
    ) {
        let mut io = BufReader::new(socket);
        while let Some(fields) = fake_resp_request(&mut io).await {
            let reply = fake_resp_reply(&data, &fields).await;
            if io.get_mut().write_all(reply.as_bytes()).await.is_err() {
                break;
            }
        }
    }

    async fn serve_fake_valkey(
        listener: tokio::net::TcpListener,
        data: Arc<Mutex<HashMap<String, String>>>,
    ) {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(serve_fake_connection(socket, data.clone()));
        }
    }

    async fn fake_valkey() -> (redis::Client, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            redis::Client::open(format!("redis://{}/0", listener.local_addr().unwrap())).unwrap();
        let data = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let server = tokio::spawn(serve_fake_valkey(listener, data));
        (client, server)
    }

    #[tokio::test]
    async fn user_consent_challenge_is_one_shot_and_binds_exact_mcp_arguments() {
        let (client, server) = fake_valkey().await;
        let state = ValkeyState::test_client(client, "fixture");
        let first = serde_json::json!({"label":"Agent review","rights":{"read":true}});
        let other = serde_json::json!({"label":"Different request","rights":{"read":true}});
        let nonce = state.issue_creation_challenge(&first).await.unwrap();
        assert!(
            !state
                .consume_creation_challenge(&nonce, &other)
                .await
                .unwrap()
        );
        assert!(
            !state
                .consume_creation_challenge(&nonce, &first)
                .await
                .unwrap()
        );
        server.abort();
    }

    #[tokio::test]
    async fn approved_consent_challenge_is_consumed_once() {
        let (client, server) = fake_valkey().await;
        let state = ValkeyState::test_client(client, "fixture");
        let request = serde_json::json!({"label":"Agent review","rights":{"read":true}});
        let nonce = state.issue_creation_challenge(&request).await.unwrap();
        assert!(
            state
                .consume_creation_challenge(&nonce, &request)
                .await
                .unwrap()
        );
        assert!(
            !state
                .consume_creation_challenge(&nonce, &request)
                .await
                .unwrap()
        );
        server.abort();
    }

    #[tokio::test]
    async fn unavailable_valkey_blocks_new_approvals() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let client = redis::Client::open(format!("redis://{address}/0")).unwrap();
        let runtime = ValkeyState::test_client(client, "fixture");
        assert!(matches!(
            runtime.attempted("bs_fixture").await,
            Err(StateError::Unavailable)
        ));
        assert!(matches!(
            runtime.mark_attempt("bs_fixture").await,
            Err(StateError::Unavailable)
        ));
    }

    async fn assert_durable_history_and_exclusive_reservation(
        client: redis::Client,
    ) -> ValkeyState {
        let runtime = ValkeyState::test_client(client.clone(), "fixture");
        assert!(!runtime.attempted("bs_deadbeef").await.unwrap());
        runtime.mark_attempt("bs_deadbeef").await.unwrap();
        drop(runtime);
        let restarted = ValkeyState::test_client(client, "fixture");
        assert!(restarted.attempted("bs_deadbeef").await.unwrap());
        assert!(!restarted.attempted("bs_other").await.unwrap());
        let concurrent = restarted.clone();
        let (one, two) = tokio::join!(
            restarted.reserve_initial_attempt("bs_concurrent"),
            concurrent.reserve_initial_attempt("bs_concurrent"),
        );
        assert_ne!(
            one.unwrap(),
            two.unwrap(),
            "only one concurrent initial Chrome connection is admitted"
        );
        restarted
    }

    async fn seeded_sqlite_pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        let policy = Configuration {
            agent_session_creation_enabled: true,
            ..Configuration::default()
        };
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&policy).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    async fn configured_store() -> (Store, String) {
        let store = Store::Sqlite(seeded_sqlite_pool().await);
        let session = store.create_session("Review".into(), None).await.unwrap();
        let mut config = store.read().await.unwrap();
        config.external_mcp_url = "http://127.0.0.1:1/mcp".into();
        store.replace(config).await.unwrap();
        (store, session.id)
    }

    async fn assert_legacy_cannot_create_group(runtime: &ValkeyState, store: &Store) {
        let legacy =
            crate::external::External::new(crate::external::PolicyClient::managed(store.clone()))
                .guarded_legacy(runtime.clone(), store.clone());
        assert!(matches!(
            legacy.connect().await,
            Err(crate::external::ExternalError::ManagedSessionRequired)
        ));
        assert!(!runtime.attempted("legacy").await.unwrap());
        assert!(matches!(
            legacy.reset().await,
            Err(crate::external::ExternalError::ManagedSessionRequired)
        ));
    }

    async fn assert_named_group_survives_restart(runtime: ValkeyState, store: Store, id: &str) {
        let sessions = Sessions::new(store.clone()).with_runtime(runtime.clone());
        let _ = sessions.connect(id).await.unwrap();
        assert!(runtime.attempted(id).await.unwrap());
        assert!(!store.read().await.unwrap().sessions[0].connection_armed);
        let recreated = Sessions::new(store).with_runtime(runtime);
        assert_eq!(
            recreated.status(id).await.unwrap()["connection_state"],
            "previous_group_may_exist"
        );
        let _ = recreated.connect(id).await.unwrap();
    }

    #[tokio::test]
    async fn attempts_survive_hand_client_recreation_and_new_connections_are_globally_admitted() {
        let (client, server) = fake_valkey().await;
        let restarted = assert_durable_history_and_exclusive_reservation(client).await;
        let (store, id) = configured_store().await;
        assert_legacy_cannot_create_group(&restarted, &store).await;
        assert_named_group_survives_restart(restarted, store, &id).await;
        server.abort();
    }
}
