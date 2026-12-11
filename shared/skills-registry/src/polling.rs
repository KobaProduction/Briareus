//! Hand-owned interval reconciliation of the active GitHub library.
//! Webhooks provide fast delivery; polling independently repairs missed pushes.
//! The table holds only current settings/status, never a history of checks.
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use serde::{Deserialize, Serialize};

use crate::{Result, SkillError, SkillStore, SourceKind, database::Database, routes::ApiError};

const DEFAULT_INTERVAL_MINUTES: i64 = 60;
const MAX_INTERVAL_MINUTES: i64 = 7 * 24 * 60;
const LEASE_SECONDS: i64 = 5 * 60;
const ERROR_RETRY_SECONDS: i64 = 5 * 60;

type PollRow = (i64, i64, i64, i64, i64, i64, String);

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX))
}
fn storage(_: sqlx::Error) -> SkillError {
    SkillError::Storage
}
fn valid_interval(value: i64) -> bool {
    value == 0 || (5..=MAX_INTERVAL_MINUTES).contains(&value)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PollingInfo {
    pub source: String,
    pub revision: i64,
    pub interval_minutes: i64,
    pub next_check_at: i64,
    pub last_checked_at: i64,
    pub last_success_at: i64,
    pub last_status: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PollingUpdate {
    revision: i64,
    source_generation: u64,
    interval_minutes: i64,
}

impl SkillStore {
    pub async fn polling_info(&self, source: &str) -> Result<PollingInfo> {
        let info = self.info(source).await?;
        if info.source.kind != SourceKind::Github {
            return Err(SkillError::InvalidSource);
        }
        let sql = "SELECT revision,interval_minutes,next_check_at,lease_until,last_checked_at,last_success_at,last_status FROM skill_poll_configs WHERE source_id=$1";
        let row: Option<PollRow> = match &self.db {
            Database::Postgres(pool) => sqlx::query_as(sql).bind(source).fetch_optional(pool).await,
            Database::Sqlite(pool) => sqlx::query_as(sql).bind(source).fetch_optional(pool).await,
        }
        .map_err(storage)?;
        let (
            revision,
            interval_minutes,
            next_check_at,
            _lease_until,
            last_checked_at,
            last_success_at,
            last_status,
        ) = row.unwrap_or((0, DEFAULT_INTERVAL_MINUTES, 0, 0, 0, 0, String::new()));
        if revision < 0 || !valid_interval(interval_minutes) {
            return Err(SkillError::Integrity);
        }
        Ok(PollingInfo {
            source: source.into(),
            revision,
            interval_minutes,
            next_check_at,
            last_checked_at,
            last_success_at,
            last_status,
        })
    }

    pub async fn set_polling(
        &self,
        source: &str,
        expected: i64,
        generation: u64,
        interval: i64,
    ) -> Result<PollingInfo> {
        if expected < 0 || !valid_interval(interval) {
            return Err(SkillError::InvalidSource);
        }
        let _lock = self.writes.lock().await;
        if self.info(source).await?.generation != generation {
            return Err(SkillError::Conflict);
        }
        if self.polling_info(source).await?.revision != expected {
            return Err(SkillError::Conflict);
        }
        // Force one prompt check on enabling/changing a schedule; zero disables it.
        let sql = "UPDATE skill_poll_configs SET revision=revision+1,interval_minutes=$1,next_check_at=0,lease_until=0 WHERE source_id=$2 AND revision=$3";
        let insert = "INSERT INTO skill_poll_configs(source_id,revision,interval_minutes) VALUES($1,1,$2) ON CONFLICT(source_id) DO NOTHING";
        macro_rules! save {
            ($pool:expr) => {{
                if expected == 0 {
                    let changed = sqlx::query(insert)
                        .bind(source)
                        .bind(interval)
                        .execute($pool)
                        .await
                        .map_err(storage)?
                        .rows_affected();
                    if changed == 1 {
                        1
                    } else {
                        sqlx::query(sql)
                            .bind(interval)
                            .bind(source)
                            .bind(expected)
                            .execute($pool)
                            .await
                            .map_err(storage)?
                            .rows_affected()
                    }
                } else {
                    sqlx::query(sql)
                        .bind(interval)
                        .bind(source)
                        .bind(expected)
                        .execute($pool)
                        .await
                        .map_err(storage)?
                        .rows_affected()
                }
            }};
        }
        let updated = match &self.db {
            Database::Postgres(pool) => save!(pool),
            Database::Sqlite(pool) => save!(pool),
        };
        if updated != 1 {
            return Err(SkillError::Conflict);
        }
        self.polling_info(source).await
    }

    pub async fn claim_poll(&self, source: &str, checked_at: i64) -> Result<bool> {
        if checked_at <= 0 {
            return Err(SkillError::InvalidSource);
        }
        let insert = "INSERT INTO skill_poll_configs(source_id,revision,interval_minutes) VALUES($1,0,60) ON CONFLICT(source_id) DO NOTHING";
        let update = "UPDATE skill_poll_configs SET next_check_at=$2+interval_minutes*60,lease_until=$3 WHERE source_id=$1 AND interval_minutes>0 AND next_check_at<=$2 AND lease_until<=$2";
        macro_rules! claim {
            ($pool:expr) => {{
                sqlx::query(insert)
                    .bind(source)
                    .execute($pool)
                    .await
                    .map_err(storage)?;
                sqlx::query(update)
                    .bind(source)
                    .bind(checked_at)
                    .bind(checked_at + LEASE_SECONDS)
                    .execute($pool)
                    .await
                    .map_err(storage)?
                    .rows_affected()
            }};
        }
        Ok(match &self.db {
            Database::Postgres(pool) => claim!(pool),
            Database::Sqlite(pool) => claim!(pool),
        } == 1)
    }

    pub async fn finish_poll(&self, source: &str, checked_at: i64, status: &str) -> Result<()> {
        if !matches!(status, "updated" | "unchanged" | "failed") {
            return Err(SkillError::InvalidSource);
        }
        let retry = checked_at.saturating_add(ERROR_RETRY_SECONDS);
        let sql = "UPDATE skill_poll_configs SET lease_until=0,last_checked_at=$1,last_status=$2,last_success_at=CASE WHEN $2 IN ('updated','unchanged') THEN $1 ELSE last_success_at END,next_check_at=CASE WHEN $2='failed' AND next_check_at>$3 THEN $3 ELSE next_check_at END WHERE source_id=$4 AND lease_until=$5";
        macro_rules! finish {
            ($pool:expr) => {
                sqlx::query(sql)
                    .bind(now())
                    .bind(status)
                    .bind(retry)
                    .bind(source)
                    .bind(checked_at + LEASE_SECONDS)
                    .execute($pool)
                    .await
                    .map_err(storage)?
                    .rows_affected()
            };
        }
        let changed = match &self.db {
            Database::Postgres(pool) => finish!(pool),
            Database::Sqlite(pool) => finish!(pool),
        };
        if changed != 1 {
            return Err(SkillError::Conflict);
        }
        Ok(())
    }
}

async fn get_polling(
    State(store): State<SkillStore>,
    Path(source): Path<String>,
) -> std::result::Result<Json<PollingInfo>, ApiError> {
    Ok(Json(store.polling_info(&source).await?))
}
async fn put_polling(
    State(store): State<SkillStore>,
    Path(source): Path<String>,
    headers: axum::http::HeaderMap,
    Json(update): Json<PollingUpdate>,
) -> std::result::Result<Json<PollingInfo>, ApiError> {
    let mut values = headers
        .get_all(briareus_skills_contracts::SKILLS_OPERATOR_HEADER)
        .iter();
    let valid = values
        .next()
        .and_then(|v| v.to_str().ok())
        .is_some_and(briareus_skills_contracts::valid_principal_key)
        && values.next().is_none();
    if !valid {
        return Err(SkillError::Denied.into());
    }
    Ok(Json(
        store
            .set_polling(
                &source,
                update.revision,
                update.source_generation,
                update.interval_minutes,
            )
            .await?,
    ))
}

pub(crate) fn admin_routes() -> Router<SkillStore> {
    Router::new().route(
        "/private/skills/sources/{source}/polling",
        get(get_polling).put(put_polling),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SourceSpec,
        database::{Database, DatabaseSettings},
    };

    #[tokio::test]
    async fn one_schedule_per_source_and_revision_guard() {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        let store = SkillStore::new(db.clone());
        let source = store
            .create(SourceSpec {
                id: "catalog".into(),
                kind: SourceKind::Github,
                repository: "Example/Workflow".into(),
                marketplace_root: String::new(),
            })
            .await
            .unwrap();
        let default = store.polling_info("catalog").await.unwrap();
        assert_eq!(default.interval_minutes, 60);
        assert_eq!(default.revision, 0);
        assert!(store.claim_poll("catalog", 1_000).await.unwrap());
        assert!(!store.claim_poll("catalog", 1_000).await.unwrap());
        store
            .finish_poll("catalog", 1_000, "unchanged")
            .await
            .unwrap();
        let successful = store.polling_info("catalog").await.unwrap();
        assert!(successful.last_success_at > 0);
        assert!(!store.claim_poll("catalog", 1_001).await.unwrap());
        let saved = store
            .set_polling("catalog", 0, source.generation, 15)
            .await
            .unwrap();
        assert_eq!(saved.interval_minutes, 15);
        assert_eq!(saved.revision, 1);
        assert!(store.claim_poll("catalog", 1_001).await.unwrap());
        store.finish_poll("catalog", 1_001, "failed").await.unwrap();
        let failed_state = store.polling_info("catalog").await.unwrap();
        assert_eq!(failed_state.last_success_at, successful.last_success_at);
        assert_eq!(
            store.polling_info("catalog").await.unwrap().next_check_at,
            1_301
        );
        assert_eq!(
            store.set_polling("catalog", 0, source.generation, 60).await,
            Err(SkillError::Conflict)
        );
        assert_eq!(
            store.set_polling("catalog", 1, source.generation, 1).await,
            Err(SkillError::InvalidSource)
        );
        let disabled = store
            .set_polling("catalog", 1, source.generation, 0)
            .await
            .unwrap();
        assert_eq!(disabled.interval_minutes, 0);
        assert!(!store.claim_poll("catalog", 1_302).await.unwrap());
        db.close().await;
    }

    #[tokio::test]
    async fn private_polling_settings_require_a_verified_operator() {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        let store = SkillStore::new(db.clone());
        let info = store
            .create(SourceSpec {
                id: "catalog".into(),
                kind: SourceKind::Github,
                repository: "Example/Workflow".into(),
                marketplace_root: String::new(),
            })
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::routes::router(store, "fixture-service-token").unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let path = format!("{root}/private/skills/sources/catalog/polling");
        let read = client
            .get(&path)
            .bearer_auth("fixture-service-token")
            .send()
            .await
            .unwrap();
        assert_eq!(read.status().as_u16(), 200);
        let state: serde_json::Value = read.json().await.unwrap();
        assert_eq!(state["interval_minutes"], 60);
        let update = serde_json::json!({"revision": 0, "source_generation": info.generation, "interval_minutes": 15});
        let denied = client
            .put(&path)
            .bearer_auth("fixture-service-token")
            .json(&update)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status().as_u16(), 403);
        let allowed = client
            .put(&path)
            .bearer_auth("fixture-service-token")
            .header(
                briareus_skills_contracts::SKILLS_OPERATOR_HEADER,
                "a".repeat(64),
            )
            .json(&update)
            .send()
            .await
            .unwrap();
        assert_eq!(allowed.status().as_u16(), 200);
        let saved: serde_json::Value = allowed.json().await.unwrap();
        assert_eq!(saved["interval_minutes"], 15);
        let stale = client
            .put(&path)
            .bearer_auth("fixture-service-token")
            .header(
                briareus_skills_contracts::SKILLS_OPERATOR_HEADER,
                "a".repeat(64),
            )
            .json(&update)
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status().as_u16(), 409);
        server.abort();
        db.close().await;
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    use crate::{
        SourceSpec,
        database::{Database, DatabaseSettings},
    };
    #[tokio::test]
    async fn existing_polling_configuration_is_upgraded_idempotently() {
        let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
            .await
            .unwrap();
        db.initialize_empty().await.unwrap();
        let store = SkillStore::new(db.clone());
        store
            .create(SourceSpec {
                id: "fixture".into(),
                kind: SourceKind::Github,
                repository: "Example/Workflow".into(),
                marketplace_root: String::new(),
            })
            .await
            .unwrap();
        let Database::Sqlite(pool) = &db else {
            unreachable!()
        };
        sqlx::query("DROP TABLE skill_poll_configs")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE skill_poll_configs(source_id VARCHAR(64) PRIMARY KEY NOT NULL,revision BIGINT NOT NULL DEFAULT 0,interval_minutes BIGINT NOT NULL DEFAULT 60,next_check_at BIGINT NOT NULL DEFAULT 0,lease_until BIGINT NOT NULL DEFAULT 0,last_checked_at BIGINT NOT NULL DEFAULT 0,last_status VARCHAR(24) NOT NULL DEFAULT '')")
            .execute(pool).await.unwrap();
        sqlx::query("INSERT INTO skill_poll_configs(source_id,interval_minutes,last_checked_at,last_status) VALUES('fixture',30,1234,'updated')")
            .execute(pool).await.unwrap();
        db.prepare_webhooks().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        let info = store.polling_info("fixture").await.unwrap();
        assert_eq!(info.interval_minutes, 30);
        assert_eq!(info.last_checked_at, 1234);
        assert_eq!(info.last_success_at, 1234);
        db.close().await;
    }
}
