//! Durable panel snapshots. Preserve existing storage keys and stale-state semantics.
use crate::{
    database::Database,
    dependencies::{Hands, ProviderError},
};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const WORKSPACE: &str = "workspace:stats";
pub const OVERVIEW: &str = "reverse:overview";
#[derive(Debug, Error)]
#[error("snapshot unavailable")]
pub struct SnapshotError;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoverageParameters {
    pub project_id: String,
    pub program: String,
    pub full: bool,
}
#[derive(Clone, Serialize)]
pub struct Metadata {
    status: String,
    updated_at: Option<DateTime<Utc>>,
    attempted_at: Option<DateTime<Utc>>,
    age_seconds: Option<f64>,
    stale: bool,
    error_type: String,
    error_message: String,
}
pub struct Snapshot {
    pub payload: Value,
    pub meta: Metadata,
}
#[derive(Clone)]
pub struct Snapshots {
    db: Database,
}
type Row = (
    String,
    String,
    String,
    i32,
    String,
    Option<NaiveDateTime>,
    Option<NaiveDateTime>,
    String,
    String,
);
fn now() -> NaiveDateTime {
    DateTime::from_timestamp_micros(Utc::now().timestamp_micros())
        .expect("valid clock")
        .naive_utc()
}
fn payload_contract(category: &str) -> Result<&'static str, SnapshotError> {
    match category {
        "workspace_stats" => Ok("FileStats"),
        "reverse_overview" => Ok("AnalysisOverview"),
        "reverse_coverage" => Ok("CoverageResult"),
        _ => Err(SnapshotError),
    }
}
fn parameters_valid(category: &str, params: &Value) -> bool {
    match category {
        "workspace_stats" | "reverse_overview" => params.as_object().is_some_and(|v| v.is_empty()),
        "reverse_coverage" => serde_json::from_value::<CoverageParameters>(params.clone())
            .is_ok_and(|v| !v.project_id.is_empty() && !v.program.is_empty()),
        _ => false,
    }
}
fn parse(row: Row) -> Result<(Snapshot, bool), SnapshotError> {
    let (category, params, payload, refresh, status, updated, attempted, error_type, error_message) =
        row;
    let contract = payload_contract(&category)?;
    let params: Value = serde_json::from_str(&params).map_err(|_| SnapshotError)?;
    if !parameters_valid(&category, &params) {
        return Err(SnapshotError);
    }
    let raw: Option<Value> = serde_json::from_str(&payload).ok();
    let valid = raw.as_ref().is_some_and(|p| {
        p.as_object().is_some_and(|v| v.is_empty()) || crate::wire::valid(contract, p)
    });
    let age =
        updated.map(|t| (Utc::now().naive_utc() - t).num_milliseconds().max(0) as f64 / 1000.0);
    if !valid {
        return Ok((
            Snapshot {
                payload: json!({}),
                meta: Metadata {
                    status: "pending".into(),
                    updated_at: None,
                    attempted_at: None,
                    age_seconds: None,
                    stale: true,
                    error_type: "SnapshotContractMismatch".into(),
                    error_message: "Cached snapshot does not match its contract; refresh required."
                        .into(),
                },
            },
            true,
        ));
    }
    Ok((
        Snapshot {
            payload: raw.ok_or(SnapshotError)?,
            meta: Metadata {
                status,
                updated_at: updated.map(|t| t.and_utc()),
                attempted_at: attempted.map(|t| t.and_utc()),
                age_seconds: age,
                stale: age.is_none_or(|a| a >= f64::from(refresh)),
                error_type,
                error_message,
            },
        },
        false,
    ))
}
macro_rules! exec {($db:expr,$sql:expr $(,$arg:expr)* $(,)?)=>{{
    match $db{Database::Postgres(p)=>sqlx::query($sql)$(.bind($arg))*.execute(p).await.map(|r|r.rows_affected()),
    Database::Sqlite(p)=>sqlx::query($sql)$(.bind($arg))*.execute(p).await.map(|r|r.rows_affected())}.map_err(|_|SnapshotError)
}}}
impl Snapshots {
    pub fn new(db: Database) -> Self {
        Self { db }
    }
    pub async fn ensure(
        &self,
        key: &str,
        category: &str,
        params: Value,
        seconds: i32,
    ) -> Result<(), SnapshotError> {
        if !parameters_valid(category, &params) || seconds <= 0 || key.is_empty() || key.len() > 256
        {
            return Err(SnapshotError);
        }
        let params = params.to_string();
        exec!(
            &self.db,
            "INSERT INTO cached_snapshots(key,category,parameters_json,payload_json,refresh_after_seconds,status,error_type,error_message,created_at) VALUES($1,$2,$3,'{}',$4,'pending','','',$5) ON CONFLICT(key) DO NOTHING",
            key,
            category,
            &params,
            seconds,
            now()
        )?;
        Ok(())
    }
    pub async fn get(&self, key: &str) -> Result<Option<Snapshot>, SnapshotError> {
        let q = "SELECT category,parameters_json,payload_json,refresh_after_seconds,status,updated_at,attempted_at,error_type,error_message FROM cached_snapshots WHERE key=$1";
        let row: Option<Row> = match &self.db {
            Database::Postgres(p) => sqlx::query_as(q).bind(key).fetch_optional(p).await,
            Database::Sqlite(p) => sqlx::query_as(q).bind(key).fetch_optional(p).await,
        }
        .map_err(|_| SnapshotError)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let original = row.2.clone();
        let (snapshot, repair) = parse(row)?;
        if repair {
            exec!(
                &self.db,
                "UPDATE cached_snapshots SET payload_json='{}',status='pending',updated_at=NULL,attempted_at=NULL,error_type='SnapshotContractMismatch',error_message='Cached snapshot does not match its contract; refresh required.' WHERE key=$1 AND payload_json=$2",
                key,
                &original
            )?;
        }
        Ok(Some(snapshot))
    }
    pub async fn view(&self, key: &str) -> Result<(Value, Value), SnapshotError> {
        Ok(match self.get(key).await? {
            Some(s) => (
                s.payload,
                serde_json::to_value(s.meta).map_err(|_| SnapshotError)?,
            ),
            None => (json!({}), json!({})),
        })
    }
    pub async fn claim(&self, key: &str, seconds: i64) -> Result<bool, SnapshotError> {
        let t = now();
        let cutoff = t - chrono::Duration::seconds(seconds);
        // Successful snapshots follow their normal refresh cadence.
        // Back off only failed or interrupted attempts, not ready data.
        let retry = t - chrono::Duration::seconds(60);
        let changed = exec!(
            &self.db,
            "UPDATE cached_snapshots SET status='refreshing',attempted_at=$1 WHERE key=$2 AND (updated_at IS NULL OR updated_at<=$3) AND (status='ready' OR attempted_at IS NULL OR attempted_at<=$4)",
            t,
            key,
            cutoff,
            retry
        )?;
        Ok(changed == 1)
    }
    pub async fn success(&self, key: &str, payload: Value) -> Result<(), SnapshotError> {
        let q = "SELECT category FROM cached_snapshots WHERE key=$1";
        let category: String = match &self.db {
            Database::Postgres(p) => sqlx::query_scalar(q).bind(key).fetch_one(p).await,
            Database::Sqlite(p) => sqlx::query_scalar(q).bind(key).fetch_one(p).await,
        }
        .map_err(|_| SnapshotError)?;
        if !crate::wire::valid(payload_contract(&category)?, &payload) {
            return Err(SnapshotError);
        }
        let payload = payload.to_string();
        exec!(
            &self.db,
            "UPDATE cached_snapshots SET payload_json=$1,status='ready',updated_at=$2,attempted_at=$2,error_type='',error_message='' WHERE key=$3",
            &payload,
            now(),
            key
        )?;
        Ok(())
    }
    pub async fn error(&self, key: &str) -> Result<(), SnapshotError> {
        exec!(
            &self.db,
            "UPDATE cached_snapshots SET status='error',attempted_at=$1,error_type='ProviderUnavailable',error_message='Snapshot refresh failed' WHERE key=$2",
            now(),
            key
        )?;
        Ok(())
    }
    pub async fn coverage_due(
        &self,
    ) -> Result<Vec<(String, CoverageParameters, i32)>, SnapshotError> {
        let q = "SELECT key,parameters_json,refresh_after_seconds FROM cached_snapshots WHERE category='reverse_coverage' ORDER BY created_at LIMIT 5000";
        let rows: Vec<(String, String, i32)> = match &self.db {
            Database::Postgres(p) => sqlx::query_as(q).fetch_all(p).await,
            Database::Sqlite(p) => sqlx::query_as(q).fetch_all(p).await,
        }
        .map_err(|_| SnapshotError)?;
        rows.into_iter()
            .map(|(k, p, s)| Ok((k, serde_json::from_str(&p).map_err(|_| SnapshotError)?, s)))
            .collect()
    }
}
pub fn coverage_key(p: &CoverageParameters) -> String {
    let mode = if p.full { "full" } else { "quick" };
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{}\0{}\0{}", p.project_id, p.program, mode))
    );
    format!("reverse:coverage:{mode}:{}", &digest[..24])
}

#[derive(Deserialize)]
struct Overview {
    projects: Vec<Project>,
    workers: Vec<Worker>,
}
#[derive(Deserialize)]
struct Project {
    project_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    session: String,
}
#[derive(Deserialize)]
struct Worker {
    worker_index: i64,
    project_id: Option<String>,
    #[serde(default)]
    running: bool,
}

pub async fn overview(h: &Hands) -> Result<Value, ProviderError> {
    let mut raw = h.call("analysis-g", "list_projects", json!({})).await?;
    let parsed: Overview =
        serde_json::from_value(raw.clone()).map_err(|_| ProviderError::Failed)?;
    let projects = raw["projects"]
        .as_array_mut()
        .ok_or(ProviderError::Failed)?;
    for (p, t) in projects.iter_mut().zip(parsed.projects) {
        p["worker_index"] = json!(
            parsed
                .workers
                .iter()
                .find(|w| w.project_id.as_deref() == Some(&t.project_id))
                .map(|w| w.worker_index)
        );
        let parent = t.path.rsplit_once('/').map(|(s, _)| s).unwrap_or("");
        p["group"] = json!(if matches!(parent, "" | "/" | "/projects") {
            "Root"
        } else {
            parent.strip_prefix("/projects/").unwrap_or(parent)
        });
        p["name"] = json!(t.name);
    }
    projects.sort_by_key(|v| {
        (
            v["group"].as_str().unwrap_or("").to_lowercase(),
            v["name"].as_str().unwrap_or("").to_lowercase(),
        )
    });
    Ok(raw)
}
pub fn analysis_summary(v: Value) -> Value {
    let p = serde_json::from_value::<Overview>(v).ok();
    json!({"projects":p.as_ref().map_or(0,|p|p.projects.len()),
        "active_sessions":p.as_ref().map_or(0,|p|p.projects.iter().filter(|v|v.session=="active").count()),
        "workers":p.as_ref().map_or(0,|p|p.workers.len()),
        "running_workers":p.as_ref().map_or(0,|p|p.workers.iter().filter(|v|v.running).count())})
}
pub async fn coverage(h: &Hands, p: &CoverageParameters) -> Result<Value, ProviderError> {
    let count = h
        .call(
            "analysis-g",
            "get_action_count",
            json!({"project_id":p.project_id,"program":p.program}),
        )
        .await?;
    let total = count["action_count"]
        .as_u64()
        .ok_or(ProviderError::Failed)?;
    let listing=h.call("analysis-g","list_actions_enhanced",json!({"project_id":p.project_id,"program":p.program,"offset":0,"limit":total.max(10000)})).await?;
    let actions = listing["actions"].as_array().ok_or(ProviderError::Failed)?;
    let addresses: Vec<_> = actions
        .iter()
        .filter_map(|a| a["address"].as_str())
        .collect();
    // Do not falsely claim full coverage when the provider truncated a listing.
    if addresses.len() < (total as usize) {
        return Err(ProviderError::Failed);
    }
    let approximate = !p.full && addresses.len() > 50;
    let selected = if approximate {
        (0..50)
            .map(|i| addresses[(i * (addresses.len() - 1) + 24) / 49])
            .collect::<Vec<_>>()
    } else {
        addresses.clone()
    };
    let mut results = Vec::new();
    for batch in selected.chunks(20) {
        let v=h.call("analysis-g","measure_action_documentation",json!({"project_id":p.project_id,"program":p.program,"addresses":batch.join(","),"compact":true})).await?;
        results.extend(
            v["results"]
                .as_array()
                .ok_or(ProviderError::Failed)?
                .iter()
                .cloned(),
        );
    }
    let scores: Vec<_> = results
        .iter()
        .filter_map(|r| r["effective_score"].as_f64())
        .collect();
    let raw: Vec<_> = results
        .iter()
        .filter_map(|r| r["completeness_score"].as_f64())
        .collect();
    let round = |n: f64| (n * 10.0).round() / 10.0;
    let avg = |s: &[f64]| {
        if s.is_empty() {
            0.0
        } else {
            round(s.iter().sum::<f64>() / s.len() as f64)
        }
    };
    let pct = |n: usize| {
        if scores.is_empty() {
            0.0
        } else {
            round(n as f64 * 100.0 / scores.len() as f64)
        }
    };
    let complete = scores.iter().filter(|s| **s >= 80.0).count();
    let strong = scores.iter().filter(|s| **s >= 60.0 && **s < 80.0).count();
    let partial = scores.iter().filter(|s| **s >= 40.0 && **s < 60.0).count();
    let low = scores.iter().filter(|s| **s < 40.0).count();
    let flag = |name: &str| {
        results
            .iter()
            .filter(|v| v[name].as_bool() == Some(true))
            .count()
    };
    Ok(
        json!({"project_id":p.project_id,"program":p.program,"total_functions":total.max(addresses.len() as u64),"approximate":approximate,"sample_size":selected.len(),"evaluated_functions":scores.len(),"average_effective_score":avg(&scores),"average_raw_score":avg(&raw),"complete_80_plus":complete,"complete_80_plus_percent":pct(complete),"strong_60_79":strong,"strong_60_79_percent":pct(strong),"partial_40_59":partial,"partial_40_59_percent":pct(partial),"low_under_40":low,"low_under_40_percent":pct(low),"custom_named":flag("has_custom_name"),"plate_documented":flag("has_plate_comment"),"prototype_set":flag("has_prototype"),"return_type_resolved":flag("return_type_resolved")}),
    )
}
