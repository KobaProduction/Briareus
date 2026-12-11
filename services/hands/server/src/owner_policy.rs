//! Server-owned durable execution limits. Control Panel is a replaceable
//! administration client, not a read path for terminal and job admission.
use crate::settings::Policy;
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{env, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;

pub const PATH: &str = "/internal/server/terminal-policy";

#[derive(Clone)]
pub struct Store(PgPool);
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revisioned {
    pub revision: i64,
    pub policy: Policy,
}

#[derive(Debug)]
enum Failure {
    Invalid,
    Conflict,
    Storage,
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (code, message) = match self {
            Self::Invalid => (StatusCode::UNPROCESSABLE_ENTITY, "invalid terminal policy"),
            Self::Conflict => (StatusCode::CONFLICT, "terminal policy changed"),
            Self::Storage => (
                StatusCode::SERVICE_UNAVAILABLE,
                "terminal policy unavailable",
            ),
        };
        (code, Json(serde_json::json!({"message":message}))).into_response()
    }
}
fn connection_options() -> Result<PgConnectOptions> {
    let read = |key: &str, fallback: &str| env::var(key).unwrap_or_else(|_| fallback.into());
    let password = read("POSTGRES_PASSWORD", "");
    ensure!(
        !password.is_empty(),
        "Server PostgreSQL password is required"
    );
    let port: u16 = read("POSTGRES_PORT", "5432").parse()?;
    Ok(PgConnectOptions::new_without_pgpass()
        .host(&read("POSTGRES_HOST", "postgres"))
        .port(port)
        .username(&read("POSTGRES_USERNAME", "postgres"))
        .password(&password)
        .database(&read("POSTGRES_DATABASE", "briareus")))
}

impl Store {
    /// Accept an explicitly provisioned owner database pool.
    /// No default policy or Control Panel fallback is created.
    pub fn from_pool(pool: PgPool) -> Self {
        Self(pool)
    }

    pub async fn from_env() -> Result<Self> {
        let options = connection_options()?;
        let pool = PgPoolOptions::new()
            .max_connections(3)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(options)
            .await
            .context("Server owner PostgreSQL connection unavailable")?;
        let store = Self(pool);
        // Missing or untransferred state is a startup error, never a permissive default.
        store
            .read()
            .await
            .context("Server owner policy not migrated")?;
        Ok(store)
    }

    pub async fn read(&self) -> Result<Revisioned> {
        let (revision, max_concurrent_processes, max_exec_timeout_seconds, max_job_runtime_seconds):
            (i64, i32, i32, i32) = sqlx::query_as(
            "SELECT revision,max_concurrent_processes,max_exec_timeout_seconds,max_job_runtime_seconds FROM server_hand.terminal_policy WHERE id=1",
        )
        .fetch_one(&self.0)
        .await?;
        ensure!(revision > 0, "invalid terminal policy revision");
        let policy = Policy {
            max_concurrent_processes: usize::try_from(max_concurrent_processes)?,
            max_exec_timeout_seconds: u64::try_from(max_exec_timeout_seconds)?,
            max_job_runtime_seconds: u64::try_from(max_job_runtime_seconds)?,
        }
        .validate()?;
        Ok(Revisioned { revision, policy })
    }

    fn validated_columns(next: &Revisioned) -> std::result::Result<(i32, i32, i32), Failure> {
        if next.revision <= 0 || next.revision == i64::MAX {
            return Err(Failure::Invalid);
        }
        let policy = next.policy.validate().map_err(|_| Failure::Invalid)?;
        Ok((
            i32::try_from(policy.max_concurrent_processes).map_err(|_| Failure::Invalid)?,
            i32::try_from(policy.max_exec_timeout_seconds).map_err(|_| Failure::Invalid)?,
            i32::try_from(policy.max_job_runtime_seconds).map_err(|_| Failure::Invalid)?,
        ))
    }

    async fn replace(&self, next: Revisioned) -> std::result::Result<Revisioned, Failure> {
        let (concurrent, exec, job) = Self::validated_columns(&next)?;
        let updated = sqlx::query(
            "UPDATE server_hand.terminal_policy SET revision=revision+1,max_concurrent_processes=$1,max_exec_timeout_seconds=$2,max_job_runtime_seconds=$3 WHERE id=1 AND revision=$4",
        ).bind(concurrent).bind(exec).bind(job).bind(next.revision)
            .execute(&self.0).await.map_err(|_| Failure::Storage)?;
        if updated.rows_affected() != 1 {
            return Err(Failure::Conflict);
        }
        Ok(Revisioned {
            revision: next.revision + 1,
            policy: next.policy,
        })
    }
}

#[derive(Clone)]
struct Admission {
    bearer: Arc<str>,
    host: HeaderValue,
}
async fn authorize(State(expected): State<Admission>, request: Request, next: Next) -> Response {
    let mut keys = request.headers().get_all(header::AUTHORIZATION).iter();
    let valid_key = keys.next().is_some_and(|got| {
        let bytes = got.as_bytes();
        bytes.len() == expected.bearer.len() && bool::from(bytes.ct_eq(expected.bearer.as_bytes()))
    }) && keys.next().is_none();
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let valid_host = hosts.next().is_some_and(|got| got == expected.host) && hosts.next().is_none();
    let mut response = if !valid_key {
        StatusCode::UNAUTHORIZED.into_response()
    } else if !valid_host {
        StatusCode::FORBIDDEN.into_response()
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub fn router(store: Store, token: &str) -> Result<Router> {
    ensure!(
        !token.is_empty() && token == token.trim(),
        "private token required"
    );
    let auth = Admission {
        bearer: Arc::from(format!("Bearer {token}")),
        host: HeaderValue::from_static("server-mcp-hand:8000"),
    };
    Ok(Router::new()
        .route(PATH, get(get_policy).put(put_policy))
        .layer(middleware::from_fn_with_state(auth, authorize))
        .with_state(store))
}
async fn get_policy(State(store): State<Store>) -> std::result::Result<Json<Revisioned>, Failure> {
    Ok(Json(store.read().await.map_err(|_| Failure::Storage)?))
}
async fn put_policy(
    State(store): State<Store>,
    Json(next): Json<Revisioned>,
) -> std::result::Result<Json<Revisioned>, Failure> {
    Ok(Json(store.replace(next).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn private_listener() -> (String, tokio::task::JoinHandle<()>) {
        // Deliberately unreachable: all rejected requests must fail before storage access.
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(100))
            .connect_lazy_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(1)
                    .username("postgres")
                    .database("unavailable"),
            );
        let app = router(Store(pool), "fixture-token").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}{PATH}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, server)
    }

    async fn assert_wrong_private_token(client: &reqwest::Client, url: &str) {
        let reply = client
            .put(url)
            .bearer_auth("wrong-token")
            .header(reqwest::header::HOST, "server-mcp-hand:8000")
            .json(&Revisioned {
                revision: 1,
                policy: Policy::default(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), reqwest::StatusCode::UNAUTHORIZED);
    }

    async fn assert_private_denials(client: &reqwest::Client, url: &str) {
        assert_eq!(
            client.get(url).send().await.unwrap().status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        let wrong_host = client
            .get(url)
            .bearer_auth("fixture-token")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_host.status(), reqwest::StatusCode::FORBIDDEN);
        assert_wrong_private_token(client, url).await;
    }

    #[tokio::test]
    async fn private_management_denies_untrusted_token_and_host() {
        let (url, server) = private_listener().await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_private_denials(&client, &url).await;
        server.abort();
    }
}
