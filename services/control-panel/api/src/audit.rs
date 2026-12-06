//! Typed invocation audit. Batch writes and retention are transactional.
use chrono::{DateTime, NaiveDateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;
use thiserror::Error;
use uuid::Uuid;

use crate::{database::Database, policies::Policies};

const MAX_PAYLOAD: usize = 65536;
const REDACTED: &str = "<redacted>";

#[derive(Debug, Error)]
pub enum AuditError {
    #[error("invalid invocation audit request")]
    Invalid,
    #[error("invocation audit unavailable")]
    Storage,
}
fn storage(_: sqlx::Error) -> AuditError {
    AuditError::Storage
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Success,
    Error,
}
impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
        }
    }
    fn parse(s: &str) -> Result<Self, AuditError> {
        match s {
            "success" => Ok(Self::Success),
            "error" => Ok(Self::Error),
            _ => Err(AuditError::Storage),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    #[serde(default)]
    pub request_id: String,
    pub module: String,
    pub tool: String,
    #[serde(default)]
    pub account_id: String,
    #[serde(default)]
    pub provider: String,
    pub status: Status,
    pub duration_ms: f64,
    #[serde(default)]
    pub error_type: String,
    #[serde(default)]
    pub arguments_json: String,
    #[serde(default)]
    pub result_json: String,
    #[serde(default)]
    pub error_message: String,
}
impl Event {
    fn valid(&self) -> bool {
        !self.module.is_empty()
            && self.module.chars().count() <= 64
            && !self.tool.is_empty()
            && self.tool.chars().count() <= 256
            && self.request_id.chars().count() <= 128
            && self.account_id.chars().count() <= 128
            && self.provider.chars().count() <= 32
            && self.error_type.chars().count() <= 256
            && self.duration_ms.is_finite()
            && self.duration_ms >= 0.0
            && [&self.arguments_json, &self.result_json, &self.error_message]
                .iter()
                .all(|v| v.len() <= 1024 * 1024)
    }
    fn sanitized(mut self, capture: bool) -> Self {
        // Old Hand instances can flush audit during a rolling deployment.
        if briareus_service_catalog::is_retired_service_id(&self.module) {
            self.module = "analysis-r".into();
        }
        if capture {
            self.arguments_json = redact_json(&self.arguments_json);
            self.result_json = redact_json(&self.result_json);
            self.error_message = bounded(redact_text(&self.error_message));
        } else {
            self.arguments_json.clear();
            self.result_json.clear();
            self.error_message.clear();
        }
        self
    }
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Invocation {
    pub id: String,
    #[serde(flatten)]
    pub event: Event,
    pub occurred_at: DateTime<Utc>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventBatch {
    pub events: Vec<Event>,
}
#[derive(Serialize)]
pub struct Recent {
    pub events: Vec<Invocation>,
    pub count: usize,
}
#[derive(Clone, Debug)]
pub struct Filter {
    pub limit: i64,
    pub offset: i64,
    pub cursor: Option<(NaiveDateTime, String)>,
    pub module: String,
    pub tool: String,
    pub provider: String,
    pub account_id: String,
    pub status: Option<Status>,
    pub search: String,
}
impl Default for Filter {
    fn default() -> Self {
        Self {
            limit: 100,
            offset: 0,
            cursor: None,
            module: String::new(),
            tool: String::new(),
            provider: String::new(),
            account_id: String::new(),
            status: None,
            search: String::new(),
        }
    }
}
impl Filter {
    fn valid(&self) -> bool {
        (1..=500).contains(&self.limit)
            && self.offset >= 0
            && self.module.chars().count() <= 64
            && self.tool.chars().count() <= 256
            && self.provider.chars().count() <= 32
            && self.account_id.chars().count() <= 128
            && self.search.chars().count() <= 256
            && self
                .cursor
                .as_ref()
                .is_none_or(|(_, id)| !id.is_empty() && id.len() <= 128)
    }
}
#[derive(Serialize)]
pub struct Page {
    pub events: Vec<Invocation>,
    pub total: i64,
    pub count: usize,
    pub has_more: bool,
    pub next_cursor_at: Option<DateTime<Utc>>,
    pub next_cursor_id: String,
}
#[derive(Serialize)]
pub struct Summary {
    pub total: i64,
    pub errors: i64,
    pub error_rate: f64,
    pub average_duration_ms: f64,
}

fn sensitive(key: &str) -> bool {
    let key = key.to_lowercase().replace('-', "_");
    matches!(
        key.as_str(),
        "authorization"
            | "cookie"
            | "set_cookie"
            | "token"
            | "access_token"
            | "refresh_token"
            | "password"
            | "secret"
            | "client_secret"
            | "credential"
            | "private_key"
            | "private_key_pem"
            | "api_key"
            | "download_url"
            | "jwt"
            | "id_token"
    ) || [
        "_token",
        "_password",
        "_secret",
        "_credential",
        "_private_key",
        "_api_key",
        "_jwt",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
}
static PATTERNS: LazyLock<Vec<(Regex, bool)>> = LazyLock::new(|| {
    [
    (r"(?i)(\bauthorization\s*[:=]\s*)(?:bearer\s+)?[^\s,;]+",true),
    (r"(?i)(\b(?:private-token|job-token)\s*[:=]\s*)[^\s,;]+",true),
    (r"(?i)(\bBearer\s+)[^\s,;]+",true),
    (r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b",false),
    (r"(?i)(\b(?:access_token|refresh_token|token|password|secret|client_secret|api_key)\s*[:=]\s*)[^\s&;,]+",true),
    (r"(?is)-----BEGIN [^-\r\n]*PRIVATE KEY-----.*?-----END [^-\r\n]*PRIVATE KEY-----",false),
].into_iter().map(|(s,group)|(Regex::new(s).expect("static audit redaction pattern"),group)).collect()
});
fn redact_text(value: &str) -> String {
    let mut value = value.to_owned();
    for (pattern, group) in PATTERNS.iter() {
        value = pattern
            .replace_all(&value, if *group { "${1}<redacted>" } else { REDACTED })
            .into_owned();
    }
    value
}
pub(crate) fn redact_value(value: &mut Value) {
    match value {
        Value::Object(v) => {
            for (k, v) in v.iter_mut() {
                if sensitive(k) {
                    *v = Value::String(REDACTED.into());
                } else {
                    redact_value(v);
                }
            }
        }
        Value::Array(v) => {
            for v in v.iter_mut() {
                redact_value(v);
            }
        }
        Value::String(v) => *v = redact_text(v),
        _ => {}
    }
}
fn bounded(value: String) -> String {
    // Character count matches the former wire contract; do not split UTF-8.
    value.chars().take(MAX_PAYLOAD).collect()
}
fn redact_json(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    // Never persist opaque malformed/truncated JSON which may contain a
    // partially quoted credential and cannot be structurally redacted.
    let Ok(mut parsed) = serde_json::from_str::<Value>(value) else {
        return REDACTED.into();
    };
    redact_value(&mut parsed);
    bounded(parsed.to_string())
}

type Row = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    f64,
    String,
    String,
    String,
    String,
    NaiveDateTime,
);
fn decode(row: Row) -> Result<Invocation, AuditError> {
    let (
        id,
        request_id,
        module,
        tool,
        account_id,
        provider,
        status,
        duration_ms,
        error_type,
        arguments_json,
        result_json,
        error_message,
        occurred_at,
    ) = row;
    let event = Event {
        request_id,
        module,
        tool,
        account_id,
        provider,
        status: Status::parse(&status)?,
        duration_ms,
        error_type,
        arguments_json,
        result_json,
        error_message,
    };
    if !event.valid() {
        return Err(AuditError::Storage);
    }
    Ok(Invocation {
        id,
        event,
        occurred_at: occurred_at.and_utc(),
    })
}
fn now() -> NaiveDateTime {
    DateTime::from_timestamp_micros(Utc::now().timestamp_micros())
        .expect("valid current time")
        .naive_utc()
}
const INSERT: &str = "INSERT INTO invocations(id,request_id,module,tool,account_id,provider,status,duration_ms,error_type,arguments_json,result_json,error_message,occurred_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)";
const FILTERS: &str = " WHERE ($1='' OR module=$1) AND ($2='' OR tool=$2) AND ($3='' OR provider=$3) AND ($4='' OR account_id=$4) AND ($5='' OR status=$5) AND ($6='' OR LOWER(module) LIKE LOWER($6) OR LOWER(tool) LIKE LOWER($6) OR LOWER(request_id) LIKE LOWER($6) OR LOWER(provider) LIKE LOWER($6) OR LOWER(account_id) LIKE LOWER($6))";
// SQLx requires static SQL; the repeated literal is checked against FILTERS
// in the contract tests. All caller values are bound.
const COUNT: &str = "SELECT count(*) FROM invocations WHERE ($1='' OR module=$1) AND ($2='' OR tool=$2) AND ($3='' OR provider=$3) AND ($4='' OR account_id=$4) AND ($5='' OR status=$5) AND ($6='' OR LOWER(module) LIKE LOWER($6) OR LOWER(tool) LIKE LOWER($6) OR LOWER(request_id) LIKE LOWER($6) OR LOWER(provider) LIKE LOWER($6) OR LOWER(account_id) LIKE LOWER($6))";
const PAGE: &str = "SELECT id,request_id,module,tool,account_id,provider,status,duration_ms,error_type,arguments_json,result_json,error_message,occurred_at FROM invocations WHERE ($1='' OR module=$1) AND ($2='' OR tool=$2) AND ($3='' OR provider=$3) AND ($4='' OR account_id=$4) AND ($5='' OR status=$5) AND ($6='' OR LOWER(module) LIKE LOWER($6) OR LOWER(tool) LIKE LOWER($6) OR LOWER(request_id) LIKE LOWER($6) OR LOWER(provider) LIKE LOWER($6) OR LOWER(account_id) LIKE LOWER($6)) AND ($7='' OR occurred_at<$8 OR (occurred_at=$8 AND id<$7)) ORDER BY occurred_at DESC,id DESC LIMIT $9 OFFSET $10";

#[derive(Clone)]
pub struct Audit {
    db: Database,
    policies: Policies,
}
impl Audit {
    pub fn new(db: Database, policies: Policies) -> Self {
        Self { db, policies }
    }
    pub async fn record_many(&self, events: Vec<Event>) -> Result<Vec<Invocation>, AuditError> {
        if events.is_empty() || events.len() > 128 || events.iter().any(|e| !e.valid()) {
            return Err(AuditError::Invalid);
        }
        let policy = self
            .policies
            .audit()
            .await
            .map_err(|_| AuditError::Storage)?;
        if !policy.logging_enabled {
            return Ok(vec![]);
        }
        let events: Vec<_> = events
            .into_iter()
            .map(|event| Invocation {
                id: Uuid::new_v4().to_string(),
                event: event.sanitized(policy.logging_capture_payloads),
                occurred_at: now().and_utc(),
            })
            .collect();
        macro_rules! write_batch {
            ($pool:expr) => {{
                let mut tx = $pool.begin().await.map_err(storage)?;
                for e in &events {
                    let v = &e.event;
                    sqlx::query(INSERT)
                        .bind(&e.id)
                        .bind(&v.request_id)
                        .bind(&v.module)
                        .bind(&v.tool)
                        .bind(&v.account_id)
                        .bind(&v.provider)
                        .bind(v.status.as_str())
                        .bind(v.duration_ms)
                        .bind(&v.error_type)
                        .bind(&v.arguments_json)
                        .bind(&v.result_json)
                        .bind(&v.error_message)
                        .bind(e.occurred_at.naive_utc())
                        .execute(&mut *tx)
                        .await
                        .map_err(storage)?;
                }
                tx.commit().await.map_err(storage)?;
            }};
        }
        match &self.db {
            Database::Postgres(p) => write_batch!(p),
            Database::Sqlite(p) => write_batch!(p),
        }
        Ok(events)
    }
    pub async fn query(&self, f: Filter) -> Result<Page, AuditError> {
        if !f.valid() {
            return Err(AuditError::Invalid);
        }
        debug_assert!(COUNT.ends_with(FILTERS) && PAGE.contains(FILTERS));
        let status = f.status.map(Status::as_str).unwrap_or("");
        let pattern = if f.search.trim().is_empty() {
            String::new()
        } else {
            format!("%{}%", f.search.trim())
        };
        let (at, id) = f.cursor.clone().unwrap_or((now(), String::new()));
        let offset = if f.cursor.is_some() { 0 } else { f.offset };
        macro_rules! binds {
            ($q:expr) => {
                $q.bind(&f.module)
                    .bind(&f.tool)
                    .bind(&f.provider)
                    .bind(&f.account_id)
                    .bind(status)
                    .bind(&pattern)
            };
        }
        macro_rules! query {
            ($pool:expr) => {{
                let mut tx = $pool.begin().await.map_err(storage)?;
                let total: i64 = binds!(sqlx::query_scalar(COUNT))
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(storage)?;
                let rows: Vec<Row> = binds!(sqlx::query_as(PAGE))
                    .bind(&id)
                    .bind(at)
                    .bind(f.limit + 1)
                    .bind(offset)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(storage)?;
                tx.commit().await.map_err(storage)?;
                (total, rows)
            }};
        }
        let (total, mut rows) = match &self.db {
            Database::Postgres(p) => query!(p),
            Database::Sqlite(p) => query!(p),
        };
        let has_more = rows.len() > f.limit as usize;
        rows.truncate(f.limit as usize);
        let events = rows
            .into_iter()
            .map(decode)
            .collect::<Result<Vec<_>, _>>()?;
        let (next_cursor_at, next_cursor_id) = if has_more {
            let tail = events.last().ok_or(AuditError::Storage)?;
            (Some(tail.occurred_at), tail.id.clone())
        } else {
            (None, String::new())
        };
        Ok(Page {
            count: events.len(),
            events,
            total,
            has_more,
            next_cursor_at,
            next_cursor_id,
        })
    }
    pub async fn recent(&self, limit: i64) -> Result<Recent, AuditError> {
        let p = self
            .query(Filter {
                limit: limit.clamp(1, 500),
                ..Default::default()
            })
            .await?;
        Ok(Recent {
            events: p.events,
            count: p.count,
        })
    }
    pub async fn delete(&self, id: &str) -> Result<bool, AuditError> {
        let q = "DELETE FROM invocations WHERE id=$1";
        let result = match &self.db {
            Database::Postgres(p) => sqlx::query(q)
                .bind(id)
                .execute(p)
                .await
                .map(|r| r.rows_affected()),
            Database::Sqlite(p) => sqlx::query(q)
                .bind(id)
                .execute(p)
                .await
                .map(|r| r.rows_affected()),
        }
        .map_err(storage)?;
        Ok(result != 0)
    }
    pub async fn clear(&self) -> Result<u64, AuditError> {
        let q = "DELETE FROM invocations";
        match &self.db {
            Database::Postgres(p) => sqlx::query(q).execute(p).await.map(|r| r.rows_affected()),
            Database::Sqlite(p) => sqlx::query(q).execute(p).await.map(|r| r.rows_affected()),
        }
        .map_err(storage)
    }
    pub async fn summary(&self) -> Result<Summary, AuditError> {
        let q = "SELECT count(*),count(CASE WHEN status='error' THEN 1 END),COALESCE(avg(duration_ms),0.0) FROM invocations";
        let (total, errors, avg): (i64, i64, f64) = match &self.db {
            Database::Postgres(p) => sqlx::query_as(q).fetch_one(p).await,
            Database::Sqlite(p) => sqlx::query_as(q).fetch_one(p).await,
        }
        .map_err(storage)?;
        Ok(Summary {
            total,
            errors,
            error_rate: if total == 0 {
                0.0
            } else {
                (errors as f64 * 1000.0 / total as f64).round() / 10.0
            },
            average_duration_ms: (avg * 10.0).round() / 10.0,
        })
    }
    pub async fn cleanup(&self) -> Result<u64, AuditError> {
        let p = self
            .policies
            .audit()
            .await
            .map_err(|_| AuditError::Storage)?;
        let cutoff = now() - chrono::Duration::days(p.logging_retention_days.into());
        macro_rules! cleanup{($pool:expr)=>{{
            let mut tx=$pool.begin().await.map_err(storage)?;
            let old=sqlx::query("DELETE FROM invocations WHERE occurred_at<$1").bind(cutoff).execute(&mut *tx).await.map_err(storage)?.rows_affected();
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM invocations").fetch_one(&mut *tx).await.map_err(storage)?;
            let overflow=(count-i64::from(p.logging_max_records)).max(0);
            let extra=if overflow>0{sqlx::query("DELETE FROM invocations WHERE id IN (SELECT id FROM invocations ORDER BY occurred_at,id LIMIT $1)").bind(overflow).execute(&mut *tx).await.map_err(storage)?.rows_affected()}else{0};
            tx.commit().await.map_err(storage)?;
            Ok(old+extra)
        }}}
        match &self.db {
            Database::Postgres(pool) => cleanup!(pool),
            Database::Sqlite(pool) => cleanup!(pool),
        }
    }
}
