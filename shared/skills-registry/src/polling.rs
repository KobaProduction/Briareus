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

const POLLING_ROUTE: &str = "/private/skills/sources/{source}/polling";

macro_rules! save_polling_config {
    ($pool:expr, $source:expr, $expected:expr, $interval:expr) => {{
        let update = "UPDATE skill_poll_configs SET revision=revision+1,interval_minutes=$1,next_check_at=0,lease_until=0 WHERE source_id=$2 AND revision=$3";
        let insert = "INSERT INTO skill_poll_configs(source_id,revision,interval_minutes) VALUES($1,1,$2) ON CONFLICT(source_id) DO NOTHING";
        if $expected == 0 {
            let inserted = sqlx::query(insert)
                .bind($source).bind($interval).execute($pool).await.map_err(storage)?.rows_affected();
            if inserted == 1 { 1 } else {
                sqlx::query(update).bind($interval).bind($source).bind($expected)
                    .execute($pool).await.map_err(storage)?.rows_affected()
            }
        } else {
            sqlx::query(update).bind($interval).bind($source).bind($expected)
                .execute($pool).await.map_err(storage)?.rows_affected()
        }
    }};
}

macro_rules! claim_poll_config {
    ($pool:expr, $source:expr, $checked_at:expr) => {{
        let insert = "INSERT INTO skill_poll_configs(source_id,revision,interval_minutes) VALUES($1,0,60) ON CONFLICT(source_id) DO NOTHING";
        let update = "UPDATE skill_poll_configs SET next_check_at=$2+interval_minutes*60,lease_until=$3 WHERE source_id=$1 AND interval_minutes>0 AND next_check_at<=$2 AND lease_until<=$2";
        sqlx::query(insert).bind($source).execute($pool).await.map_err(storage)?;
        sqlx::query(update).bind($source).bind($checked_at).bind($checked_at + LEASE_SECONDS)
            .execute($pool).await.map_err(storage)?.rows_affected()
    }};
}

macro_rules! finish_poll_config {
    ($pool:expr, $source:expr, $checked_at:expr, $retry:expr, $status:expr) => {{
        let sql = "UPDATE skill_poll_configs SET lease_until=0,last_checked_at=$1,last_status=$2,last_success_at=CASE WHEN $2 IN ('updated','unchanged') THEN $1 ELSE last_success_at END,next_check_at=CASE WHEN $2='failed' AND next_check_at>$3 THEN $3 ELSE next_check_at END WHERE source_id=$4 AND lease_until=$5";
        sqlx::query(sql).bind(now()).bind($status).bind($retry).bind($source)
            .bind($checked_at + LEASE_SECONDS).execute($pool).await.map_err(storage)?.rows_affected()
    }};
}

async fn polling_row(db: &Database, source: &str) -> Result<Option<PollRow>> {
    let sql = "SELECT revision,interval_minutes,next_check_at,lease_until,last_checked_at,last_success_at,last_status FROM skill_poll_configs WHERE source_id=$1";
    match db {
        Database::Postgres(pool) => sqlx::query_as(sql)
            .bind(source)
            .fetch_optional(pool)
            .await
            .map_err(storage),
        Database::Sqlite(pool) => sqlx::query_as(sql)
            .bind(source)
            .fetch_optional(pool)
            .await
            .map_err(storage),
    }
}

fn default_poll_row() -> PollRow {
    (0, DEFAULT_INTERVAL_MINUTES, 0, 0, 0, 0, String::new())
}

async fn validate_polling_change(
    store: &SkillStore,
    source: &str,
    expected: i64,
    generation: u64,
) -> Result<()> {
    if store.info(source).await?.generation != generation
        || store.polling_info(source).await?.revision != expected
    {
        return Err(SkillError::Conflict);
    }
    Ok(())
}

fn polling_fields(row: Option<PollRow>) -> PollRow {
    row.unwrap_or_else(default_poll_row)
}

fn validate_polling_fields(revision: i64, interval_minutes: i64) -> Result<()> {
    if revision < 0 || !valid_interval(interval_minutes) {
        return Err(SkillError::Integrity);
    }
    Ok(())
}

fn polling_info_from_row(source: &str, row: Option<PollRow>) -> Result<PollingInfo> {
    let (revision, minutes, next_check, _, last_check, last_success, status) = polling_fields(row);
    validate_polling_fields(revision, minutes)?;
    Ok(PollingInfo {
        source: source.into(),
        revision,
        interval_minutes: minutes,
        next_check_at: next_check,
        last_checked_at: last_check,
        last_success_at: last_success,
        last_status: status,
    })
}

fn verified_operator_header(headers: &axum::http::HeaderMap) -> bool {
    let mut values = headers
        .get_all(briareus_skills_contracts::SKILLS_OPERATOR_HEADER)
        .iter();
    values
        .next()
        .and_then(|value| value.to_str().ok())
        .is_some_and(briareus_skills_contracts::valid_principal_key)
        && values.next().is_none()
}

impl SkillStore {
    pub async fn polling_info(&self, source: &str) -> Result<PollingInfo> {
        if self.info(source).await?.source.kind != SourceKind::Github {
            return Err(SkillError::InvalidSource);
        }
        let row = polling_row(&self.db, source).await?;
        polling_info_from_row(source, row)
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
        validate_polling_change(self, source, expected, generation).await?;
        let updated = match &self.db {
            Database::Postgres(pool) => save_polling_config!(pool, source, expected, interval),
            Database::Sqlite(pool) => save_polling_config!(pool, source, expected, interval),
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
        let updated = match &self.db {
            Database::Postgres(pool) => claim_poll_config!(pool, source, checked_at),
            Database::Sqlite(pool) => claim_poll_config!(pool, source, checked_at),
        };
        Ok(updated == 1)
    }

    pub async fn finish_poll(&self, source: &str, checked_at: i64, status: &str) -> Result<()> {
        if !matches!(status, "updated" | "unchanged" | "failed") {
            return Err(SkillError::InvalidSource);
        }
        let retry = checked_at.saturating_add(ERROR_RETRY_SECONDS);
        let changed = match &self.db {
            Database::Postgres(pool) => {
                finish_poll_config!(pool, source, checked_at, retry, status)
            }
            Database::Sqlite(pool) => finish_poll_config!(pool, source, checked_at, retry, status),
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
    if !verified_operator_header(&headers) {
        return Err(SkillError::Denied.into());
    }
    let info = store
        .set_polling(
            &source,
            update.revision,
            update.source_generation,
            update.interval_minutes,
        )
        .await?;
    Ok(Json(info))
}

pub(crate) fn admin_routes() -> Router<SkillStore> {
    Router::new().route(POLLING_ROUTE, get(get_polling).put(put_polling))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SourceSpec,
        database::{Database, DatabaseSettings},
    };

    #[test]
    fn row_projection_ignores_the_internal_lease_and_rejects_invalid_revision() {
        let row = (2, 30, 21, 999, 22, 23, "unchanged".into());
        let info = polling_info_from_row("catalog", Some(row)).unwrap();
        assert_eq!(info.source, "catalog");
        assert_eq!((info.revision, info.interval_minutes), (2, 30));
        assert_eq!(info.next_check_at, 21);
        assert_eq!(info.last_checked_at, 22);
        assert_eq!(info.last_success_at, 23);
        assert_eq!(info.last_status, "unchanged");
        let invalid = (-1, 30, 21, 999, 22, 23, String::new());
        assert_eq!(
            polling_info_from_row("catalog", Some(invalid)),
            Err(SkillError::Integrity)
        );
    }

    async fn create_polling_store() -> (Database, SkillStore, u64) {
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
        (db, store, source.generation)
    }

    async fn assert_initial_polling_state(store: &SkillStore) -> PollingInfo {
        let default = store.polling_info("catalog").await.unwrap();
        assert_eq!((default.interval_minutes, default.revision), (60, 0));
        assert!(store.claim_poll("catalog", 1_000).await.unwrap());
        assert!(!store.claim_poll("catalog", 1_000).await.unwrap());
        store
            .finish_poll("catalog", 1_000, "unchanged")
            .await
            .unwrap();
        let successful = store.polling_info("catalog").await.unwrap();
        assert!(successful.last_success_at > 0);
        assert!(!store.claim_poll("catalog", 1_001).await.unwrap());
        successful
    }

    async fn assert_polling_schedule_update(
        store: &SkillStore,
        generation: u64,
        last_success_at: i64,
    ) {
        let saved = store
            .set_polling("catalog", 0, generation, 15)
            .await
            .unwrap();
        assert_eq!((saved.interval_minutes, saved.revision), (15, 1));
        assert!(store.claim_poll("catalog", 1_001).await.unwrap());
        store.finish_poll("catalog", 1_001, "failed").await.unwrap();
        let failed = store.polling_info("catalog").await.unwrap();
        assert_eq!(failed.last_success_at, last_success_at);
        assert_eq!(failed.next_check_at, 1_301);
        assert_eq!(
            store.set_polling("catalog", 0, generation, 60).await,
            Err(SkillError::Conflict)
        );
        assert_eq!(
            store.set_polling("catalog", 1, generation, 1).await,
            Err(SkillError::InvalidSource)
        );
    }

    async fn assert_polling_disabled(store: &SkillStore, generation: u64) {
        let disabled = store
            .set_polling("catalog", 1, generation, 0)
            .await
            .unwrap();
        assert_eq!(disabled.interval_minutes, 0);
        assert!(!store.claim_poll("catalog", 1_302).await.unwrap());
    }

    #[tokio::test]
    async fn one_schedule_per_source_and_revision_guard() {
        let (db, store, generation) = create_polling_store().await;
        let successful = assert_initial_polling_state(&store).await;
        assert_polling_schedule_update(&store, generation, successful.last_success_at).await;
        assert_polling_disabled(&store, generation).await;
        db.close().await;
    }

    struct PollingApiFixture {
        db: Database,
        path: String,
        server: tokio::task::JoinHandle<()>,
        update: serde_json::Value,
    }

    async fn create_polling_api_store() -> (Database, SkillStore, u64) {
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
        (db, store, info.generation)
    }

    async fn assert_polling_write_status(
        client: &reqwest::Client,
        fixture: &PollingApiFixture,
        operator: bool,
        status: u16,
    ) {
        let response = polling_put(client, &fixture.path, &fixture.update, operator).await;
        assert_eq!(response.status().as_u16(), status);
    }

    async fn start_polling_api() -> PollingApiFixture {
        let (db, store, generation) = create_polling_api_store().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let path = format!(
            "http://{}/private/skills/sources/catalog/polling",
            listener.local_addr().unwrap()
        );
        let app = crate::routes::router(store, "fixture-service-token").unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let update =
            serde_json::json!({"revision":0,"source_generation":generation,"interval_minutes":15});
        PollingApiFixture {
            db,
            path,
            server,
            update,
        }
    }

    async fn polling_put(
        client: &reqwest::Client,
        path: &str,
        update: &serde_json::Value,
        operator: bool,
    ) -> reqwest::Response {
        let request = client
            .put(path)
            .bearer_auth("fixture-service-token")
            .json(update);
        let request = if operator {
            request.header(
                briareus_skills_contracts::SKILLS_OPERATOR_HEADER,
                "a".repeat(64),
            )
        } else {
            request
        };
        request.send().await.unwrap()
    }

    async fn assert_polling_read(client: &reqwest::Client, path: &str) {
        let response = client
            .get(path)
            .bearer_auth("fixture-service-token")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        let state: serde_json::Value = response.json().await.unwrap();
        assert_eq!(state["interval_minutes"], 60);
    }

    #[tokio::test]
    async fn private_polling_settings_require_a_verified_operator() {
        let fixture = start_polling_api().await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_polling_read(&client, &fixture.path).await;
        assert_polling_write_status(&client, &fixture, false, 403).await;
        assert_polling_write_status(&client, &fixture, true, 200).await;
        assert_polling_write_status(&client, &fixture, true, 409).await;
        fixture.server.abort();
        fixture.db.close().await;
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    use crate::{
        SourceSpec,
        database::{Database, DatabaseSettings},
    };
    async fn create_legacy_polling_table(db: &Database) {
        let Database::Sqlite(pool) = db else {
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
    }

    async fn create_legacy_polling_store() -> (Database, SkillStore) {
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
        create_legacy_polling_table(&db).await;
        (db, store)
    }

    #[tokio::test]
    async fn existing_polling_configuration_is_upgraded_idempotently() {
        let (db, store) = create_legacy_polling_store().await;
        db.prepare_webhooks().await.unwrap();
        db.prepare_webhooks().await.unwrap();
        let info = store.polling_info("fixture").await.unwrap();
        assert_eq!(
            (
                info.interval_minutes,
                info.last_checked_at,
                info.last_success_at
            ),
            (30, 1234, 1234)
        );
        db.close().await;
    }
}
