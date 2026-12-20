//! Native C output is an artifact, not another analysis database.
//! Each returned function is accounted for by its exact native address.
use crate::project_resume::{PartialCheckpoint, ResumeInput};
use std::{collections::BTreeSet, time::Duration};

use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    sync::watch,
};
use uuid::Uuid;

use crate::{
    engine::EngineError,
    project_analysis::{get, request},
    projects::ProjectLease,
    transfer::{ProjectOutput, Transfers},
};

const PAGE: usize = 256;
const MAX_FUNCTIONS: usize = 100_000;
pub(crate) const MAX_JOB_EXPORT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct Function {
    pub(crate) name: String,
    pub(crate) address: String,
    pub(crate) selector: String,
}

const NATIVE_IDENTITY_FIELDS: &[&str] = &[
    "source_sha256",
    "engine_build",
    "domain_file_id",
    "domain_file_version",
    "domain_file_last_modified_ms",
    "language",
    "compiler",
    "image_base",
    "function_count",
    "external_function_count",
];

fn verified_resume_identity(value: &Value) -> bool {
    value["source_sha256"]
        .as_str()
        .is_some_and(|sha| sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
        && value["domain_file_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
        && value["domain_file_version"].as_i64().is_some()
        && value["domain_file_last_modified_ms"]
            .as_i64()
            .is_some_and(|stamp| stamp > 0)
        && ["language", "compiler", "image_base", "engine_build"]
            .iter()
            .all(|key| value[*key].as_str().is_some_and(|field| !field.is_empty()))
}

pub(crate) async fn identity(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
) -> Result<Value, EngineError> {
    let value = get(lease, "/get_current_program_info", &[("program", name)]).await?;
    if value["name"].as_str() != Some(name) || value["path"].as_str() != Some(path) {
        return Err(EngineError::InvalidResponse);
    }
    let mut result = json!({"name":name,"path":path});
    for field in NATIVE_IDENTITY_FIELDS {
        result[*field] = value[*field].clone();
    }
    result["resume_identity_verified"] = json!(verified_resume_identity(&result));
    Ok(result)
}

fn confirmed_inventory_page(value: &Value, offset: usize) -> Result<&[Value], EngineError> {
    let rows = value["functions"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if value["offset"].as_u64() != Some(offset as u64)
        || value["limit"].as_u64() != Some(PAGE as u64)
        || value["count"].as_u64() != Some(rows.len() as u64)
        || rows.len() > PAGE
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(rows)
}

fn inventory_function(row: &Value) -> Result<Function, EngineError> {
    let field = |key: &str| {
        row[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or(EngineError::InvalidResponse)
    };
    Ok(Function {
        name: field("name")?.into(),
        address: field("address")?.into(),
        selector: selector(row)?,
    })
}

fn append_inventory_page(
    result: &mut Vec<Function>,
    seen: &mut BTreeSet<String>,
    rows: &[Value],
) -> Result<(), EngineError> {
    for row in rows {
        let function = inventory_function(row)?;
        if !seen.insert(function.selector.clone()) || result.len() >= MAX_FUNCTIONS {
            return Err(EngineError::Rejected(
                "Duplicate or excessive native function inventory".into(),
            ));
        }
        result.push(function);
    }
    Ok(())
}

async fn inventory(lease: &mut ProjectLease<'_>, name: &str) -> Result<Vec<Function>, EngineError> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    loop {
        let offset = result.len().to_string();
        let limit = PAGE.to_string();
        let value = get(
            lease,
            "/list_functions_enhanced",
            &[("program", name), ("offset", &offset), ("limit", &limit)],
        )
        .await?;
        let rows = confirmed_inventory_page(&value, result.len())?;
        append_inventory_page(&mut result, &mut seen, rows)?;
        if rows.len() < PAGE {
            break;
        }
    }
    Ok(result)
}

pub(crate) fn selector(row: &Value) -> Result<String, EngineError> {
    let field = |key: &str| {
        row[key]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 512)
            .ok_or(EngineError::InvalidResponse)
    };
    let address = field("address")?;
    if !address.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(EngineError::InvalidResponse);
    }
    if row.get("address_full").is_some() {
        Ok(field("address_full")?.to_owned())
    } else {
        Ok(format!("0x{address}"))
    }
}

pub(crate) async fn verify_entries(
    lease: &mut ProjectLease<'_>,
    name: &str,
    entries: &BTreeSet<String>,
) -> Result<(), EngineError> {
    let current: BTreeSet<_> = inventory(lease, name)
        .await?
        .into_iter()
        .map(|f| f.selector)
        .collect();
    if !entries.is_subset(&current) {
        return Err(EngineError::Rejected(
            "Recovered entry missing after durable reopen".into(),
        ));
    }
    Ok(())
}

pub(crate) struct ExportRequest<'a> {
    pub(crate) transfers: &'a Transfers,
    pub(crate) job: Uuid,
    pub(crate) path: &'a str,
    pub(crate) identity: &'a Value,
    pub(crate) timeout: u64,
    pub(crate) remaining_bytes: u64,
    pub(crate) cancel: &'a watch::Receiver<bool>,
    pub(crate) previous: Option<&'a Value>,
}
fn inventory_digest(functions: &[Function]) -> Result<String, EngineError> {
    let mut hash = Sha256::new();
    for f in functions {
        hash.update(
            serde_json::to_vec(&json!([f.selector, f.name]))
                .map_err(|_| EngineError::InvalidResponse)?,
        );
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub(crate) async fn current_inventory_digest(
    lease: &mut ProjectLease<'_>,
    name: &str,
) -> Result<String, EngineError> {
    inventory_digest(&inventory(lease, name).await?)
}

/// Independently verify the published native C artifact, including every row,
/// against the recorded manifest. Never infer coverage from a nonempty file.
#[derive(Debug)]
pub(crate) struct ExportProof {
    pub(crate) functions: u64,
    pub(crate) external: u64,
    pub(crate) bytes: u64,
}

struct ExportAudit {
    artifact_hash: Sha256,
    inventory_hash: Sha256,
    addresses: BTreeSet<String>,
    offset: u64,
    rows: u64,
    summary: bool,
}

struct ExportRecordContext<'a> {
    identity: &'a Value,
    coverage: &'a Value,
    count: u64,
    reported: u64,
}

struct ExportCoverage<'a> {
    identity: &'a Value,
    artifact: &'a Value,
    path: &'a str,
    count: u64,
    external: u64,
    reported: u64,
}

fn function_row_fields(value: &Value) -> Result<(&str, &str), EngineError> {
    let address = value["address"]
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= 512)
        .ok_or(EngineError::InvalidResponse)?;
    let name = value["name"]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or(EngineError::InvalidResponse)?;
    if value["event"] != "function"
        || value["status"] != "succeeded"
        || value["c"]
            .as_str()
            .is_none_or(|text| text.trim().is_empty())
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok((address, name))
}

fn stored_export_value(
    value: &Value,
    context: &ExportRecordContext<'_>,
) -> Result<(), EngineError> {
    ExportAudit::header(
        value,
        context.identity,
        context.coverage,
        context.count,
        context.reported,
    )
}
impl ExportAudit {
    fn new() -> Self {
        Self {
            artifact_hash: Sha256::new(),
            inventory_hash: Sha256::new(),
            addresses: BTreeSet::new(),
            offset: 0,
            rows: 0,
            summary: false,
        }
    }

    fn header(
        value: &Value,
        identity: &Value,
        coverage: &Value,
        count: u64,
        reported: u64,
    ) -> Result<(), EngineError> {
        if value["event"] != "program"
            || value["backend"] != "ghidra-native"
            || value["identity"] != *identity
            || value["inventory_sha256"] != coverage["inventory_sha256"]
            || value["listed_functions"].as_u64() != Some(count)
            || value["native_function_count"].as_u64() != Some(reported)
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok(())
    }

    fn function(&mut self, value: &Value, count: u64) -> Result<(), EngineError> {
        let (address, name) = function_row_fields(value)?;
        if self.rows >= count || !self.addresses.insert(address.to_owned()) {
            return Err(EngineError::InvalidResponse);
        }
        self.inventory_hash.update(
            serde_json::to_vec(&json!([address, name]))
                .map_err(|_| EngineError::InvalidResponse)?,
        );
        self.rows += 1;
        Ok(())
    }

    fn record_value(
        &mut self,
        value: &Value,
        context: &ExportRecordContext<'_>,
    ) -> Result<(), EngineError> {
        if self.offset == 0 {
            stored_export_value(value, context)
        } else if value["event"] == "summary" {
            if value != context.coverage || self.rows != context.count {
                return Err(EngineError::InvalidResponse);
            }
            self.summary = true;
            Ok(())
        } else {
            self.function(value, context.count)
        }
    }

    fn record(
        &mut self,
        line: &[u8],
        context: &ExportRecordContext<'_>,
    ) -> Result<(), EngineError> {
        self.artifact_hash.update(line);
        let value: Value =
            serde_json::from_slice(line).map_err(|_| EngineError::InvalidResponse)?;
        self.record_value(&value, context)?;
        self.offset += line.len() as u64;
        Ok(())
    }

    fn digests(&self, artifact: &Value, coverage: &Value) -> Result<(), EngineError> {
        if artifact["sha256"] != format!("{:x}", self.artifact_hash.clone().finalize())
            || coverage["inventory_sha256"]
                != format!("{:x}", self.inventory_hash.clone().finalize())
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok(())
    }

    async fn finalize(
        &self,
        reader: &mut BufReader<tokio::fs::File>,
        artifact: &Value,
        count: u64,
        size: u64,
    ) -> Result<(), EngineError> {
        let mut extra = [0u8; 1];
        if !self.summary
            || self.rows != count
            || self.offset != size
            || reader
                .read(&mut extra)
                .await
                .map_err(|_| EngineError::InvalidResponse)?
                != 0
        {
            return Err(EngineError::InvalidResponse);
        }
        self.digests(artifact, &artifact["coverage"])
    }
}

fn complete_dimensions(
    identity: &Value,
    artifact: &Value,
) -> Result<(u64, u64, u64, u64), EngineError> {
    let coverage = &artifact["coverage"];
    let count = coverage["listed_functions"]
        .as_u64()
        .filter(|value| *value <= MAX_FUNCTIONS as u64)
        .ok_or(EngineError::InvalidResponse)?;
    let external = coverage["external_without_local_body"]
        .as_u64()
        .ok_or(EngineError::InvalidResponse)?;
    let reported = identity["function_count"]
        .as_u64()
        .ok_or(EngineError::InvalidResponse)?;
    let size = artifact["size_bytes"]
        .as_u64()
        .ok_or(EngineError::InvalidResponse)?;
    Ok((count, external, reported, size))
}

fn complete_export_counts(
    identity: &Value,
    artifact: &Value,
    path: &str,
) -> Result<(u64, u64, u64, u64), EngineError> {
    let (count, external, reported, size) = complete_dimensions(identity, artifact)?;
    validate_complete_coverage(&ExportCoverage {
        identity,
        artifact,
        path,
        count,
        external,
        reported,
    })?;
    Ok((count, external, reported, size))
}

fn validate_complete_coverage(context: &ExportCoverage<'_>) -> Result<(), EngineError> {
    let coverage = &context.artifact["coverage"];
    if context.identity["path"] != context.path
        || context.artifact["durable_prefix"] == true
        || coverage["complete"] != true
        || coverage["event"] != "summary"
        || coverage["native_function_count"].as_u64() != Some(context.reported)
        || context.count.checked_add(context.external) != Some(context.reported)
        || context.identity["external_function_count"]
            .as_u64()
            .unwrap_or(0)
            != context.external
    {
        return Err(EngineError::InvalidResponse);
    }
    validate_successful_coverage(coverage, context.count)
}

fn validate_successful_coverage(coverage: &Value, count: u64) -> Result<(), EngineError> {
    if coverage["succeeded"].as_u64() != Some(count)
        || coverage["failed"] != 0
        || coverage["not_attempted"] != 0
        || coverage["unknown"].as_u64().unwrap_or(0) != 0
        || coverage["cancelled"] == true
        || coverage["interrupted"] == true
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

async fn read_export_row(
    reader: &mut BufReader<tokio::fs::File>,
    remaining: u64,
) -> Result<Vec<u8>, EngineError> {
    let mut line = Vec::new();
    let n = (&mut *reader)
        .take((64 * 1024 * 1024 + 1).min(remaining))
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| EngineError::InvalidResponse)?;
    if n == 0 || n > 64 * 1024 * 1024 || line.last() != Some(&b'\n') {
        return Err(EngineError::InvalidResponse);
    }
    Ok(line)
}

async fn scan_complete_export(
    reader: &mut BufReader<tokio::fs::File>,
    audit: &mut ExportAudit,
    context: &ExportRecordContext<'_>,
    size: u64,
) -> Result<(), EngineError> {
    while audit.offset < size {
        let line = read_export_row(reader, size - audit.offset).await?;
        if audit.summary {
            return Err(EngineError::InvalidResponse);
        }
        audit.record(&line, context)?;
    }
    Ok(())
}

pub(crate) async fn verify_complete_export(
    transfers: &Transfers,
    path: &str,
    identity: &Value,
    artifact: &Value,
) -> Result<ExportProof, EngineError> {
    let (count, external, reported, size) = complete_export_counts(identity, artifact, path)?;
    let mut reader = BufReader::new(transfers.open_project_checkpoint(artifact, path)?);
    let mut audit = ExportAudit::new();
    let context = ExportRecordContext {
        identity,
        coverage: &artifact["coverage"],
        count,
        reported,
    };
    scan_complete_export(&mut reader, &mut audit, &context, size).await?;
    audit.finalize(&mut reader, artifact, count, size).await?;
    Ok(ExportProof {
        functions: audit.rows,
        external,
        bytes: size,
    })
}

pub(crate) struct ExportOutcome {
    pub(crate) manifest: Value,
    pub(crate) interrupted: bool,
}

struct ExportBatch<'a> {
    spec: ExportRequest<'a>,
    functions: Vec<Function>,
    name: String,
    digest: String,
    reported: u64,
    external: u64,
}

#[derive(Default)]
struct ExportStats {
    succeeded: usize,
    failed: usize,
    reused: usize,
    unknown: usize,
}

enum ExportRow {
    Success(Value, bool),
    Failed(Value),
    Unknown,
}

struct ExportProgress {
    output: ProjectOutput,
    partial: Option<PartialCheckpoint>,
    stats: ExportStats,
}

impl<'a> ExportBatch<'a> {
    fn source_counts(identity: &Value) -> Result<(u64, u64), EngineError> {
        let reported = identity["function_count"]
            .as_u64()
            .ok_or(EngineError::InvalidResponse)?;
        let external = identity["external_function_count"].as_u64().unwrap_or(0);
        Ok((reported, external))
    }

    async fn prepare(
        lease: &mut ProjectLease<'_>,
        spec: ExportRequest<'a>,
    ) -> Result<Self, EngineError> {
        let name = spec.identity["name"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?
            .to_owned();
        let functions = inventory(lease, &name).await?;
        let digest = inventory_digest(&functions)?;
        let (reported, external) = Self::source_counts(spec.identity)?;
        Ok(Self {
            spec,
            functions,
            name,
            digest,
            reported,
            external,
        })
    }

    fn header(&self) -> Value {
        json!({"event":"program","identity":self.spec.identity,
            "backend":"ghidra-native","inventory_sha256":self.digest,
            "listed_functions":self.functions.len(),"native_function_count":self.reported})
    }

    fn checkpoint(&self, manifest: Value, stats: &ExportStats) -> Value {
        let count = self.functions.len();
        let mut artifact = manifest;
        artifact["coverage"] = json!({"event":"summary","complete":false,
            "inventory_sha256":self.digest,"listed_functions":count,
            "native_function_count":self.reported,
            "external_without_local_body":self.external,
            "succeeded":stats.succeeded,"failed":stats.failed,
            "not_attempted":count-stats.succeeded-stats.failed});
        json!({"event":"durable_export_prefix","path":self.spec.path,
            "export":{"identity":self.spec.identity,"artifact":artifact,"reused":false}})
    }

    fn complete(&self, stats: &ExportStats) -> bool {
        (self.functions.len() as u64).checked_add(self.external) == Some(self.reported)
            && stats.failed == 0
            && stats.unknown == 0
            && self.not_attempted(stats) == 0
    }

    fn not_attempted(&self, stats: &ExportStats) -> usize {
        self.functions.len() - stats.succeeded - stats.failed - stats.unknown
    }

    fn summary(&self, stats: &ExportStats) -> Value {
        let not_attempted = self.not_attempted(stats);
        let mut result = json!({"event":"summary","listed_functions":self.functions.len(),
            "native_function_count":self.reported,"succeeded":stats.succeeded,
            "failed":stats.failed,"complete":self.complete(stats),
            "external_without_local_body":self.external,
            "not_attempted":not_attempted,
            "cancelled":*self.spec.cancel.borrow() && not_attempted>0,
            "inventory_sha256":self.digest});
        if stats.reused > 0 {
            result["reused_functions"] = json!(stats.reused);
        }
        if stats.unknown > 0 {
            result["unknown"] = json!(stats.unknown);
            result["interrupted"] = json!(true);
        }
        result
    }
}

async fn previous_export(batch: &ExportBatch<'_>) -> Option<PartialCheckpoint> {
    let spec = &batch.spec;
    let previous = spec.previous?;
    PartialCheckpoint::load(
        spec.transfers,
        ResumeInput {
            previous,
            identity: spec.identity,
            path: spec.path,
            functions: &batch.functions,
            inventory_sha256: &batch.digest,
        },
    )
    .await
    .ok()
}
impl ExportProgress {
    async fn open(batch: &ExportBatch<'_>) -> Result<Self, EngineError> {
        let spec = &batch.spec;
        let mut output =
            spec.transfers
                .project_output(spec.job, spec.path, spec.remaining_bytes)?;
        let partial = previous_export(batch).await;
        output.append(&batch.header()).await?;
        Ok(Self {
            output,
            partial,
            stats: ExportStats::default(),
        })
    }

    async fn checkpoint(
        &mut self,
        batch: &ExportBatch<'_>,
        notify: &mut impl FnMut(Value) -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        let durable = self.output.durable_prefix().await?;
        notify(batch.checkpoint(durable, &self.stats))
    }

    async fn reused(&mut self, index: usize, function: &Function) -> Option<ExportRow> {
        let partial = self.partial.as_mut()?;
        partial
            .success(index, function)
            .await
            .map(|row| ExportRow::Success(row, true))
    }

    async fn append(&mut self, row: ExportRow) -> Result<(), EngineError> {
        let value = match row {
            ExportRow::Success(value, reused) => {
                self.stats.succeeded += 1;
                if reused {
                    self.stats.reused += 1;
                }
                value
            }
            ExportRow::Failed(value) => {
                self.stats.failed += 1;
                value
            }
            ExportRow::Unknown => return Err(EngineError::OutcomeUnknown),
        };
        self.output.append(&value).await
    }

    async fn publish(mut self, batch: &ExportBatch<'_>) -> Result<ExportOutcome, EngineError> {
        let summary = batch.summary(&self.stats);
        let complete = batch.complete(&self.stats);
        self.output.append(&summary).await?;
        let mut manifest = self.output.publish().await?;
        manifest["coverage"] = summary;
        verify_published_export(batch, &manifest, complete).await?;
        manifest["readback_verified"] = json!(true);
        Ok(ExportOutcome {
            manifest,
            interrupted: self.stats.unknown > 0,
        })
    }
}

async fn verify_incomplete_export(
    batch: &ExportBatch<'_>,
    manifest: &Value,
) -> Result<(), EngineError> {
    if !batch
        .spec
        .transfers
        .verify_project_output(manifest, batch.spec.path)
        .await?
    {
        return Err(EngineError::Rejected(
            "Published C artifact readback differs".into(),
        ));
    }
    Ok(())
}

async fn verify_published_export(
    batch: &ExportBatch<'_>,
    manifest: &Value,
    complete: bool,
) -> Result<(), EngineError> {
    if complete {
        verify_complete_export(
            batch.spec.transfers,
            batch.spec.path,
            batch.spec.identity,
            manifest,
        )
        .await?;
    } else {
        verify_incomplete_export(batch, manifest).await?;
    }
    Ok(())
}

fn decompiled_row(value: &Value, function: &Function) -> bool {
    value["name"].as_str() == Some(&function.name)
        && value["address"].as_str() == Some(&function.address)
        && value["decompiled"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
}

fn successful_row(function: &Function, value: &Value) -> Value {
    json!({"event":"function","address":function.selector,
        "name":function.name,"status":"succeeded","c":value["decompiled"]})
}

fn failed_row(function: &Function, reason: &str) -> Value {
    json!({"event":"function","address":function.selector,
        "name":function.name,"status":"failed","error":reason})
}

fn classify_decompile(
    result: Result<Value, EngineError>,
    function: &Function,
    confirmed: bool,
) -> Result<ExportRow, EngineError> {
    match result {
        Ok(value) if decompiled_row(&value, function) => {
            Ok(ExportRow::Success(successful_row(function, &value), false))
        }
        Ok(_) => Ok(ExportRow::Failed(failed_row(
            function,
            "Native result identity or C output invalid",
        ))),
        Err(EngineError::Rejected(error) | EngineError::CallerRejected(error)) if confirmed => {
            Ok(ExportRow::Failed(failed_row(
                function,
                &error.chars().take(1024).collect::<String>(),
            )))
        }
        Err(EngineError::OutcomeUnknown) => Ok(ExportRow::Unknown),
        Err(error) => Err(error),
    }
}

async fn decompile_row(
    lease: &mut ProjectLease<'_>,
    batch: &ExportBatch<'_>,
    function: &Function,
) -> Result<ExportRow, EngineError> {
    let timeout = batch.spec.timeout;
    let seconds = timeout.to_string();
    let result = request(
        lease,
        crate::dispatch::NativeRequest::scoped(
            Method::GET,
            "/decompile_function",
            &[
                ("program", &batch.name),
                ("address", &function.selector),
                ("timeout", &seconds),
            ],
            None,
            Duration::from_secs(timeout + 15),
        ),
    )
    .await;
    classify_decompile(result, function, lease.confirmed())
}

const BULK_LIMIT: usize = 20;

fn bulk_call(batch: &ExportBatch<'_>, group: &[Function]) -> crate::dispatch::NativeRequest {
    let ids = group
        .iter()
        .map(|f| f.selector.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let timeout = batch.spec.timeout;
    let query = [
        ("program", batch.name.as_str()),
        ("functions", ids.as_str()),
        ("structured", "true"),
        ("timeout", &timeout.to_string()),
    ];
    crate::dispatch::NativeRequest::scoped(
        Method::GET,
        "/decompile_function",
        &query,
        None,
        Duration::from_secs(timeout * group.len() as u64 + 15),
    )
}

fn bulk_row(response: &mut Value, function: &Function) -> Result<ExportRow, EngineError> {
    let row = response
        .get_mut(&function.selector)
        .map(Value::take)
        .unwrap_or_default();
    if let Some(reason) = row.as_str().filter(|s| s.starts_with("Error:")) {
        return Ok(ExportRow::Failed(failed_row(
            function,
            &reason.chars().take(1024).collect::<String>(),
        )));
    }
    classify_decompile(Ok(row), function, true)
}

async fn export_groups(
    lease: &mut ProjectLease<'_>,
    batch: &ExportBatch<'_>,
    progress: &mut ExportProgress,
    notify: &mut impl FnMut(Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    for group in batch.functions.chunks(BULK_LIMIT) {
        if *batch.spec.cancel.borrow() {
            break;
        }
        let mut response = match request(lease, bulk_call(batch, group)).await {
            Err(EngineError::OutcomeUnknown) => {
                progress.stats.unknown = group.len();
                break;
            }
            result => result?,
        };
        for function in group {
            progress.append(bulk_row(&mut response, function)?).await?;
        }
        // A bulk response is one native operation. Publish its prefix only after
        // all rows are written, before dispatching another operation.
        progress.checkpoint(batch, notify).await?;
    }
    Ok(())
}

async fn export_rows(
    lease: &mut ProjectLease<'_>,
    batch: &ExportBatch<'_>,
    progress: &mut ExportProgress,
    notify: &mut impl FnMut(Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    progress.checkpoint(batch, notify).await?;
    if progress.partial.is_none()
        && batch.functions.len() > 1
        && lease.features().await.structured_export
    {
        return export_groups(lease, batch, progress, notify).await;
    }
    export_individual(lease, batch, progress, notify).await
}

async fn export_individual(
    lease: &mut ProjectLease<'_>,
    batch: &ExportBatch<'_>,
    progress: &mut ExportProgress,
    notify: &mut impl FnMut(Value) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    for (index, function) in batch.functions.iter().enumerate() {
        if *batch.spec.cancel.borrow() {
            break;
        }
        let row = if let Some(reused) = progress.reused(index, function).await {
            reused
        } else {
            decompile_row(lease, batch, function).await?
        };
        if matches!(row, ExportRow::Unknown) {
            progress.stats.unknown = 1;
            break;
        }
        progress.append(row).await?;
        progress.checkpoint(batch, notify).await?;
    }
    Ok(())
}

pub(crate) async fn export(
    lease: &mut ProjectLease<'_>,
    spec: ExportRequest<'_>,
    mut checkpoint: impl FnMut(Value) -> Result<(), EngineError>,
) -> Result<ExportOutcome, EngineError> {
    let batch = ExportBatch::prepare(lease, spec).await?;
    let mut progress = ExportProgress::open(&batch).await?;
    export_rows(lease, &batch, &mut progress, &mut checkpoint).await?;
    progress.publish(&batch).await
}
