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
struct SnapshotStorageRow {
    category: String,
    parameters_json: String,
    payload_json: String,
    refresh_after_seconds: i32,
    status: String,
    updated_at: Option<NaiveDateTime>,
    attempted_at: Option<NaiveDateTime>,
    error_type: String,
    error_message: String,
}

impl From<Row> for SnapshotStorageRow {
    fn from(row: Row) -> Self {
        Self {
            category: row.0,
            parameters_json: row.1,
            payload_json: row.2,
            refresh_after_seconds: row.3,
            status: row.4,
            updated_at: row.5,
            attempted_at: row.6,
            error_type: row.7,
            error_message: row.8,
        }
    }
}

impl SnapshotStorageRow {
    fn validated_contract(&self) -> Result<&'static str, SnapshotError> {
        let contract = payload_contract(&self.category)?;
        let params: Value =
            serde_json::from_str(&self.parameters_json).map_err(|_| SnapshotError)?;
        if !parameters_valid(&self.category, &params) {
            return Err(SnapshotError);
        }
        Ok(contract)
    }

    fn metadata(self) -> Metadata {
        let age = self.updated_at.map(|timestamp| {
            (Utc::now().naive_utc() - timestamp)
                .num_milliseconds()
                .max(0) as f64
                / 1000.0
        });
        Metadata {
            status: self.status,
            updated_at: self.updated_at.map(|timestamp| timestamp.and_utc()),
            attempted_at: self.attempted_at.map(|timestamp| timestamp.and_utc()),
            age_seconds: age,
            stale: age.is_none_or(|value| value >= f64::from(self.refresh_after_seconds)),
            error_type: self.error_type,
            error_message: self.error_message,
        }
    }
}

impl Snapshot {
    fn contract_mismatch() -> Self {
        Self {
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
        }
    }
}

fn parse(row: Row) -> Result<(Snapshot, bool), SnapshotError> {
    let row = SnapshotStorageRow::from(row);
    let contract = row.validated_contract()?;
    let payload: Option<Value> = serde_json::from_str(&row.payload_json).ok();
    let valid = payload.as_ref().is_some_and(|value| {
        value.as_object().is_some_and(|object| object.is_empty())
            || crate::wire::valid(contract, value)
    });
    if !valid {
        return Ok((Snapshot::contract_mismatch(), true));
    }
    Ok((
        Snapshot {
            payload: payload.ok_or(SnapshotError)?,
            meta: row.metadata(),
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
    async fn repair_invalid_snapshot(
        &self,
        key: &str,
        original: &str,
    ) -> Result<(), SnapshotError> {
        exec!(
            &self.db,
            "UPDATE cached_snapshots SET payload_json='{}',status='pending',updated_at=NULL,attempted_at=NULL,error_type='SnapshotContractMismatch',error_message='Cached snapshot does not match its contract; refresh required.' WHERE key=$1 AND payload_json=$2",
            key,
            original
        )?;
        Ok(())
    }

    pub async fn get(&self, key: &str) -> Result<Option<Snapshot>, SnapshotError> {
        let sql = "SELECT category,parameters_json,payload_json,refresh_after_seconds,status,updated_at,attempted_at,error_type,error_message FROM cached_snapshots WHERE key=$1";
        let row: Option<Row> = match &self.db {
            Database::Postgres(pool) => sqlx::query_as(sql).bind(key).fetch_optional(pool).await,
            Database::Sqlite(pool) => sqlx::query_as(sql).bind(key).fetch_optional(pool).await,
        }
        .map_err(|_| SnapshotError)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let original = row.2.clone();
        let (snapshot, repair) = parse(row)?;
        if repair {
            self.repair_invalid_snapshot(key, &original).await?;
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

fn project_group(path: &str) -> &str {
    let parent = path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("");
    if matches!(parent, "" | "/" | "/projects") {
        "Root"
    } else {
        parent.strip_prefix("/projects/").unwrap_or(parent)
    }
}

fn decorate_project(entry: &mut Value, project: Project, workers: &[Worker]) {
    entry["worker_index"] = json!(
        workers
            .iter()
            .find(|worker| worker.project_id.as_deref() == Some(&project.project_id))
            .map(|worker| worker.worker_index)
    );
    entry["group"] = json!(project_group(&project.path));
    entry["name"] = json!(project.name);
}

fn sort_projects(projects: &mut [Value]) {
    projects.sort_by_key(|project| {
        (
            project["group"].as_str().unwrap_or("").to_lowercase(),
            project["name"].as_str().unwrap_or("").to_lowercase(),
        )
    });
}

pub async fn overview(hands: &Hands) -> Result<Value, ProviderError> {
    let mut raw = hands
        .call(
            "analysis-g",
            "project_read",
            json!({"operation":"list_projects"}),
        )
        .await?;
    let parsed: Overview =
        serde_json::from_value(raw.clone()).map_err(|_| ProviderError::Failed)?;
    let projects = raw["projects"]
        .as_array_mut()
        .ok_or(ProviderError::Failed)?;
    for (entry, project) in projects.iter_mut().zip(parsed.projects) {
        decorate_project(entry, project, &parsed.workers);
    }
    sort_projects(projects);
    Ok(raw)
}

pub fn analysis_summary(v: Value) -> Value {
    let p = serde_json::from_value::<Overview>(v).ok();
    json!({"projects":p.as_ref().map_or(0,|p|p.projects.len()),
        "active_sessions":p.as_ref().map_or(0,|p|p.projects.iter().filter(|v|v.session=="active").count()),
        "workers":p.as_ref().map_or(0,|p|p.workers.len()),
        "running_workers":p.as_ref().map_or(0,|p|p.workers.iter().filter(|v|v.running).count())})
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoverageVocabulary {
    Command,
    Standard,
}

impl CoverageVocabulary {
    async fn selected(hands: &Hands) -> Result<Self, ProviderError> {
        let result = hands
            .call("analysis-g", "diagnostics", json!({"topic":"mode"}))
            .await?;
        match result["mode"].as_str() {
            Some("command") => Ok(Self::Command),
            Some("standard") => Ok(Self::Standard),
            _ => Err(ProviderError::Failed),
        }
    }

    fn query(self) -> &'static str {
        match self {
            Self::Command => "query_actions",
            Self::Standard => "query_functions",
        }
    }

    fn count_key(self) -> &'static str {
        match self {
            Self::Command => "action_count",
            Self::Standard => "function_count",
        }
    }

    fn list_key(self) -> &'static str {
        match self {
            Self::Command => "actions",
            Self::Standard => "functions",
        }
    }

    fn quality_tool(self) -> &'static str {
        match self {
            Self::Command => "action_quality_read",
            Self::Standard => "function_quality_read",
        }
    }

    fn quality_operation(self) -> &'static str {
        match self {
            Self::Command => "measure_action_documentation",
            Self::Standard => "analyze_function_completeness",
        }
    }
}
struct CoverageSample {
    total: u64,
    address_count: usize,
    selected: Vec<String>,
    approximate: bool,
    mode: CoverageVocabulary,
}

impl CoverageSample {
    async fn action_count(
        hands: &Hands,
        params: &CoverageParameters,
        mode: CoverageVocabulary,
    ) -> Result<u64, ProviderError> {
        let count = hands
            .call(
                "analysis-g",
                mode.query(),
                json!({
                    "kind":"count","project_id":params.project_id,"program":params.program
                }),
            )
            .await?;
        count[mode.count_key()]
            .as_u64()
            .ok_or(ProviderError::Failed)
    }

    async fn action_listing(
        hands: &Hands,
        params: &CoverageParameters,
        offset: usize,
        mode: CoverageVocabulary,
    ) -> Result<Value, ProviderError> {
        hands
            .call(
                "analysis-g",
                mode.query(),
                json!({
                    "kind":"list","project_id":params.project_id,"program":params.program,
                    "offset":offset,"limit":1000
                }),
            )
            .await
    }

    async fn addresses(
        hands: &Hands,
        params: &CoverageParameters,
        total: u64,
        mode: CoverageVocabulary,
    ) -> Result<Vec<String>, ProviderError> {
        let count = usize::try_from(total).map_err(|_| ProviderError::Failed)?;
        if count > 100_000 {
            return Err(ProviderError::Failed);
        }
        let mut addresses = Vec::with_capacity(count);
        while addresses.len() < count {
            let listing = Self::action_listing(hands, params, addresses.len(), mode).await?;
            Self::append_coverage_addresses(&mut addresses, &listing, count, mode)?;
        }
        let unique: std::collections::BTreeSet<_> = addresses.iter().collect();
        if unique.len() != addresses.len() {
            return Err(ProviderError::Failed);
        }
        Ok(addresses)
    }

    fn append_coverage_addresses(
        addresses: &mut Vec<String>,
        listing: &Value,
        count: usize,
        mode: CoverageVocabulary,
    ) -> Result<(), ProviderError> {
        let page = listing[mode.list_key()]
            .as_array()
            .ok_or(ProviderError::Failed)?;
        if page.is_empty() || page.len() > 1000 || page.len() > count - addresses.len() {
            return Err(ProviderError::Failed);
        }
        for item in page {
            let address = item["address"]
                .as_str()
                .filter(|v| !v.is_empty() && v.len() <= 128)
                .ok_or(ProviderError::Failed)?;
            addresses.push(address.to_owned());
        }
        Ok(())
    }

    fn selected(addresses: &[String], approximate: bool) -> Vec<String> {
        if approximate {
            (0..50)
                .map(|index| addresses[(index * (addresses.len() - 1) + 24) / 49].clone())
                .collect()
        } else {
            addresses.to_vec()
        }
    }

    async fn load(hands: &Hands, params: &CoverageParameters) -> Result<Self, ProviderError> {
        let mode = CoverageVocabulary::selected(hands).await?;
        let total = Self::action_count(hands, params, mode).await?;
        let addresses = Self::addresses(hands, params, total, mode).await?;
        let approximate = !params.full && addresses.len() > 50;
        let selected = Self::selected(&addresses, approximate);
        Ok(Self {
            total,
            address_count: addresses.len(),
            selected,
            approximate,
            mode,
        })
    }

    async fn measure_batch(
        hands: &Hands,
        params: &CoverageParameters,
        batch: &[String],
        mode: CoverageVocabulary,
    ) -> Result<Vec<Value>, ProviderError> {
        let response = hands
            .call(
                "analysis-g",
                mode.quality_tool(),
                json!({
                    "operation":mode.quality_operation(),
                    "project_id":params.project_id,"program":params.program,
                    "addresses":batch.join(","),"compact":true
                }),
            )
            .await?;
        let results = response["results"]
            .as_array()
            .ok_or(ProviderError::Failed)?;
        if results.len() != batch.len() {
            return Err(ProviderError::Failed);
        }
        Ok(results.clone())
    }

    async fn measure(
        &self,
        hands: &Hands,
        params: &CoverageParameters,
    ) -> Result<Vec<Value>, ProviderError> {
        let mut results = Vec::new();
        for batch in self.selected.chunks(20) {
            results.extend(Self::measure_batch(hands, params, batch, self.mode).await?);
        }
        Ok(results)
    }
}

struct CoverageMetrics<'a> {
    results: &'a [Value],
    scores: Vec<f64>,
    raw: Vec<f64>,
}

impl<'a> CoverageMetrics<'a> {
    fn new(results: &'a [Value]) -> Self {
        Self {
            results,
            scores: results
                .iter()
                .filter_map(|value| value["effective_score"].as_f64())
                .collect(),
            raw: results
                .iter()
                .filter_map(|value| value["completeness_score"].as_f64())
                .collect(),
        }
    }

    fn rounded(value: f64) -> f64 {
        (value * 10.0).round() / 10.0
    }

    fn average(values: &[f64]) -> f64 {
        if values.is_empty() {
            0.0
        } else {
            Self::rounded(values.iter().sum::<f64>() / values.len() as f64)
        }
    }

    fn percent(&self, count: usize) -> f64 {
        if self.scores.is_empty() {
            0.0
        } else {
            Self::rounded(count as f64 * 100.0 / self.scores.len() as f64)
        }
    }

    fn band(&self, lower: f64, upper: Option<f64>) -> usize {
        self.scores
            .iter()
            .filter(|score| **score >= lower && upper.is_none_or(|limit| **score < limit))
            .count()
    }

    fn flag(&self, name: &str) -> usize {
        self.results
            .iter()
            .filter(|value| value[name].as_bool() == Some(true))
            .count()
    }

    fn counts(&self) -> (usize, usize, usize, usize) {
        let complete = self.band(80.0, None);
        let strong = self.band(60.0, Some(80.0));
        let partial = self.band(40.0, Some(60.0));
        let low = self.scores.iter().filter(|score| **score < 40.0).count();
        (complete, strong, partial, low)
    }

    fn report(&self, params: &CoverageParameters, sample: &CoverageSample) -> Value {
        let (complete, strong, partial, low) = self.counts();
        json!({
            "project_id":params.project_id,"program":params.program,
            "total_functions":sample.total.max(sample.address_count as u64),
            "approximate":sample.approximate,"sample_size":sample.selected.len(),
            "evaluated_functions":self.scores.len(),
            "average_effective_score":Self::average(&self.scores),
            "average_raw_score":Self::average(&self.raw),
            "complete_80_plus":complete,"complete_80_plus_percent":self.percent(complete),
            "strong_60_79":strong,"strong_60_79_percent":self.percent(strong),
            "partial_40_59":partial,"partial_40_59_percent":self.percent(partial),
            "low_under_40":low,"low_under_40_percent":self.percent(low),
            "custom_named":self.flag("has_custom_name"),
            "plate_documented":self.flag("has_plate_comment"),
            "prototype_set":self.flag("has_prototype"),
            "return_type_resolved":self.flag("return_type_resolved")
        })
    }
}

pub async fn coverage(hands: &Hands, params: &CoverageParameters) -> Result<Value, ProviderError> {
    let sample = CoverageSample::load(hands, params).await?;
    let results = sample.measure(hands, params).await?;
    if CoverageVocabulary::selected(hands).await? != sample.mode {
        return Err(ProviderError::Failed);
    }
    Ok(CoverageMetrics::new(&results).report(params, &sample))
}
