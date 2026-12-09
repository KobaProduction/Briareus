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

impl ValkeyState {
    pub fn from_env() -> Result<Self, StateError> {
        let var = |k: &str, default: &str| env::var(k).unwrap_or_else(|_| default.to_owned());
        let mut url = Url::parse(&var("VALKEY_URL", "redis://valkey:6379/0"))
            .map_err(|_| StateError::Configuration)?;
        let username = var("VALKEY_USERNAME", "default");
        let password = var("VALKEY_PASSWORD", "");
        let namespace = var("VALKEY_NAMESPACE", "briareus:v1");
        let environment = var("DEPLOYMENT_ENVIRONMENT", "");
        if url.scheme() != "redis"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/0"
            || username.is_empty()
            || password.is_empty()
            || !username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || namespace.is_empty()
            || namespace.len() > 64
            || !namespace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
            || environment.is_empty()
            || environment.len() > 63
            || !environment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err(StateError::Configuration);
        }
        url.set_username(&username)
            .map_err(|_| StateError::Configuration)?;
        url.set_password(Some(&password))
            .map_err(|_| StateError::Configuration)?;
        let client = redis::Client::open(url.as_str()).map_err(|_| StateError::Configuration)?;
        Ok(Self {
            client,
            prefix: format!("{namespace}:playwright:{environment}:connection:"),
        })
    }

    #[cfg(test)]
    pub(crate) fn test_client(client: redis::Client, namespace: &str) -> Self {
        Self {
            client,
            prefix: format!("{namespace}:playwright:test:connection:"),
        }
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
        session_policy::{Configuration, Store, StoreError},
        sessions::{SessionError, Sessions},
    };
    use std::{collections::HashMap, sync::Arc};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        sync::Mutex,
    };

    async fn fake_valkey() -> (redis::Client, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            redis::Client::open(format!("redis://{}/0", listener.local_addr().unwrap())).unwrap();
        let data = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let server = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let data = data.clone();
                tokio::spawn(async move {
                    let mut io = BufReader::new(socket);
                    loop {
                        let mut first = String::new();
                        if io.read_line(&mut first).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let Ok(n) = first
                            .trim()
                            .strip_prefix('*')
                            .unwrap_or("")
                            .parse::<usize>()
                        else {
                            break;
                        };
                        let mut fields = Vec::new();
                        for _ in 0..n {
                            let mut size = String::new();
                            if io.read_line(&mut size).await.unwrap_or(0) == 0 {
                                return;
                            }
                            let Ok(len) =
                                size.trim().strip_prefix('$').unwrap_or("").parse::<usize>()
                            else {
                                return;
                            };
                            if len > 1024 {
                                return;
                            }
                            let mut bytes = vec![0; len + 2];
                            if io.read_exact(&mut bytes).await.is_err() {
                                return;
                            }
                            fields.push(String::from_utf8_lossy(&bytes[..len]).to_string());
                        }
                        let command = fields
                            .first()
                            .map(String::as_str)
                            .unwrap_or("")
                            .to_ascii_uppercase();
                        let reply = match command.as_str() {
                            "GET" => {
                                let value = data.lock().await.get(&fields[1]).cloned();
                                match value {
                                    Some(v) => format!("${}\r\n{}\r\n", v.len(), v),
                                    None => "$-1\r\n".to_owned(),
                                }
                            }
                            "SET" => {
                                let mut values = data.lock().await;
                                if fields.iter().any(|field| field.eq_ignore_ascii_case("NX"))
                                    && values.contains_key(&fields[1])
                                {
                                    "$-1\r\n".to_owned()
                                } else {
                                    values.insert(fields[1].clone(), fields[2].clone());
                                    "+OK\r\n".to_owned()
                                }
                            }
                            "PING" => "+PONG\r\n".to_owned(),
                            "AUTH" | "CLIENT" | "SELECT" => "+OK\r\n".to_owned(),
                            _ => "-ERR unexpected test command\r\n".to_owned(),
                        };
                        if io.get_mut().write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (client, server)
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

    #[tokio::test]
    async fn attempts_survive_hand_client_recreation_and_restarts_do_not_rearm() {
        let (client, server) = fake_valkey().await;
        let runtime = ValkeyState::test_client(client.clone(), "fixture");
        let id = "bs_deadbeef";
        assert!(!runtime.attempted(id).await.unwrap());
        runtime.mark_attempt(id).await.unwrap();
        drop(runtime);
        let restarted = ValkeyState::test_client(client, "fixture");
        assert!(restarted.attempted(id).await.unwrap());
        assert!(!restarted.attempted("bs_other").await.unwrap());
        let concurrent_client = restarted.clone();
        let (one, two) = tokio::join!(
            restarted.reserve_initial_attempt("bs_concurrent"),
            concurrent_client.reserve_initial_attempt("bs_concurrent"),
        );
        assert_ne!(
            one.unwrap(),
            two.unwrap(),
            "only one concurrent initial Chrome connection is admitted"
        );

        let dir = tempfile::tempdir().unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(dir.path().join("policy.sqlite"))
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&Configuration::default()).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let store = Store::Sqlite(pool);
        let session = store
            .create_session("Review".to_owned(), None)
            .await
            .unwrap();
        let mut config = store.read().await.unwrap();
        config.external_mcp_url = "http://127.0.0.1:1/mcp".to_owned();
        config.sessions[0].auto_connect = false;
        store.replace(config).await.unwrap();

        let legacy =
            crate::external::External::new(crate::external::PolicyClient::managed(store.clone()))
                .guarded_legacy(restarted.clone(), store.clone());
        assert!(matches!(
            legacy.connect().await,
            Err(crate::external::ExternalError::ManagedSessionRequired)
        ));
        assert!(!restarted.attempted("legacy").await.unwrap());
        assert!(matches!(
            legacy.reset().await,
            Err(crate::external::ExternalError::ManagedSessionRequired)
        ));

        let sessions = Sessions::new(store.clone()).with_runtime(restarted.clone());
        assert!(matches!(
            sessions.connect(&session.id).await,
            Err(SessionError::Policy(StoreError::ConnectionNotArmed))
        ));
        let mut config = store.read().await.unwrap();
        config.sessions[0].connection_armed = true;
        store.replace(config).await.unwrap();
        let _ = sessions.connect(&session.id).await.unwrap();
        assert!(restarted.attempted(&session.id).await.unwrap());
        assert!(!store.read().await.unwrap().sessions[0].connection_armed);
        let after_restart = Sessions::new(store).with_runtime(restarted);
        assert_eq!(
            after_restart.status(&session.id).await.unwrap()["connection_state"],
            "manual_recovery_required"
        );
        assert!(matches!(
            after_restart.connect(&session.id).await,
            Err(SessionError::Policy(StoreError::ConnectionNotArmed))
        ));
        server.abort();
    }
}
