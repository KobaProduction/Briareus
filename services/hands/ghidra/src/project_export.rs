//! Native C output is an artifact, not another analysis database.
//! Each returned function is accounted for by its exact native address.
use crate::project_resume::PartialCheckpoint;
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
    transfer::Transfers,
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

pub(crate) async fn identity(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
) -> Result<Value, EngineError> {
    let v = get(lease, "/get_current_program_info", &[("program", name)]).await?;
    if v["name"].as_str() != Some(name) || v["path"].as_str() != Some(path) {
        return Err(EngineError::InvalidResponse);
    }
    let mut result = json!({"name":name,"path":path});
    for field in [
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
    ] {
        result[field] = v[field].clone();
    }
    result["resume_identity_verified"] = json!(
        result["source_sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && result["domain_file_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && result["domain_file_version"].as_i64().is_some()
            && result["domain_file_last_modified_ms"]
                .as_i64()
                .is_some_and(|n| n > 0)
            && ["language", "compiler", "image_base", "engine_build"]
                .iter()
                .all(|k| result[k].as_str().is_some_and(|s| !s.is_empty()))
    );
    Ok(result)
}

async fn inventory(lease: &mut ProjectLease<'_>, name: &str) -> Result<Vec<Function>, EngineError> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    loop {
        let offset = result.len().to_string();
        let limit = PAGE.to_string();
        let v = get(
            lease,
            "/list_functions_enhanced",
            &[("program", name), ("offset", &offset), ("limit", &limit)],
        )
        .await?;
        let rows = v["functions"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?;
        if v["offset"].as_u64() != Some(result.len() as u64)
            || v["limit"].as_u64() != Some(PAGE as u64)
            || v["count"].as_u64() != Some(rows.len() as u64)
            || rows.len() > PAGE
        {
            return Err(EngineError::InvalidResponse);
        }
        for row in rows {
            let field = |key: &str| {
                row[key]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(EngineError::InvalidResponse)
            };
            let name = field("name")?.to_owned();
            let address = field("address")?.to_owned();
            let selector = selector(row)?;
            if !seen.insert(selector.clone()) || result.len() >= MAX_FUNCTIONS {
                return Err(EngineError::Rejected(
                    "Duplicate or excessive native function inventory".into(),
                ));
            }
            result.push(Function {
                name,
                address,
                selector,
            });
        }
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

pub(crate) async fn verify_complete_export(
    transfers: &Transfers,
    path: &str,
    identity: &Value,
    artifact: &Value,
) -> Result<ExportProof, EngineError> {
    let invalid = || EngineError::InvalidResponse;
    let coverage = &artifact["coverage"];
    let count = coverage["listed_functions"]
        .as_u64()
        .filter(|n| *n <= MAX_FUNCTIONS as u64)
        .ok_or_else(invalid)?;
    let external = coverage["external_without_local_body"]
        .as_u64()
        .ok_or_else(invalid)?;
    let reported = identity["function_count"].as_u64().ok_or_else(invalid)?;
    let size = artifact["size_bytes"].as_u64().ok_or_else(invalid)?;
    if identity["path"] != path
        || artifact["durable_prefix"] == true
        || coverage["complete"] != true
        || coverage["event"] != "summary"
        || coverage["native_function_count"].as_u64() != Some(reported)
        || count.checked_add(external) != Some(reported)
        || identity["external_function_count"].as_u64().unwrap_or(0) != external
        || coverage["succeeded"].as_u64() != Some(count)
        || coverage["failed"] != 0
        || coverage["not_attempted"] != 0
        || coverage["unknown"].as_u64().unwrap_or(0) != 0
        || coverage["cancelled"] == true
        || coverage["interrupted"] == true
    {
        return Err(invalid());
    }
    let mut reader = BufReader::new(transfers.open_project_checkpoint(artifact, path)?);
    let mut line = Vec::new();
    let mut artifact_hash = Sha256::new();
    let mut inventory_hash = Sha256::new();
    let mut addresses = BTreeSet::new();
    let mut offset = 0u64;
    let mut rows = 0u64;
    let mut summary = false;
    while offset < size {
        line.clear();
        let n = (&mut reader)
            .take((64 * 1024 * 1024 + 1).min(size - offset))
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| invalid())?;
        if n == 0 || n > 64 * 1024 * 1024 || line.last() != Some(&b'\n') || summary {
            return Err(invalid());
        }
        artifact_hash.update(&line);
        let v: Value = serde_json::from_slice(&line).map_err(|_| invalid())?;
        if offset == 0 {
            if v["event"] != "program"
                || v["backend"] != "ghidra-native"
                || v["identity"] != *identity
                || v["inventory_sha256"] != coverage["inventory_sha256"]
                || v["listed_functions"].as_u64() != Some(count)
                || v["native_function_count"].as_u64() != Some(reported)
            {
                return Err(invalid());
            }
        } else if v["event"] == "summary" {
            if v != *coverage || rows != count {
                return Err(invalid());
            }
            summary = true;
        } else {
            let address = v["address"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 512)
                .ok_or_else(invalid)?;
            let name = v["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            if v["event"] != "function"
                || v["status"] != "succeeded"
                || v["c"].as_str().is_none_or(|s| s.trim().is_empty())
                || rows >= count
                || !addresses.insert(address.to_owned())
            {
                return Err(invalid());
            }
            inventory_hash
                .update(serde_json::to_vec(&json!([address, name])).map_err(|_| invalid())?);
            rows += 1;
        }
        offset += n as u64;
    }
    let mut extra = [0u8; 1];
    if !summary
        || rows != count
        || offset != size
        || reader.read(&mut extra).await.map_err(|_| invalid())? != 0
        || artifact["sha256"] != format!("{:x}", artifact_hash.finalize())
        || coverage["inventory_sha256"] != format!("{:x}", inventory_hash.finalize())
    {
        return Err(invalid());
    }
    Ok(ExportProof {
        functions: rows,
        external,
        bytes: size,
    })
}

pub(crate) struct ExportOutcome {
    pub(crate) manifest: Value,
    pub(crate) interrupted: bool,
}

pub(crate) async fn export(
    lease: &mut ProjectLease<'_>,
    spec: ExportRequest<'_>,
    mut checkpoint: impl FnMut(Value) -> Result<(), EngineError>,
) -> Result<ExportOutcome, EngineError> {
    let ExportRequest {
        transfers,
        job,
        path,
        identity,
        timeout,
        remaining_bytes,
        cancel,
        previous,
    } = spec;
    let name = identity["name"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?;
    let functions = inventory(lease, name).await?;
    let count = functions.len();
    let timeout_string = timeout.to_string();
    let mut output = transfers.project_output(job, path, remaining_bytes)?;
    let inventory_sha256 = inventory_digest(&functions)?;
    let reported = identity["function_count"]
        .as_u64()
        .ok_or(EngineError::InvalidResponse)?;
    let external = identity["external_function_count"].as_u64().unwrap_or(0);
    let mut partial = if let Some(previous) = previous {
        PartialCheckpoint::load(
            transfers,
            previous,
            identity,
            path,
            &functions,
            &inventory_sha256,
        )
        .await
        .ok()
    } else {
        None
    };
    output.append(&json!({"event":"program","identity":identity,"backend":"ghidra-native",
        "inventory_sha256":inventory_sha256,"listed_functions":count,"native_function_count":reported})).await?;
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut reused = 0usize;
    let mut unknown = 0usize;
    let prefix = |manifest: Value, succeeded: usize, failed: usize| {
        let mut artifact = manifest;
        artifact["coverage"] = json!({"event":"summary","complete":false,
            "inventory_sha256":inventory_sha256,"listed_functions":count,
            "native_function_count":reported,"external_without_local_body":external,
            "succeeded":succeeded,"failed":failed,"not_attempted":count-succeeded-failed});
        json!({"event":"durable_export_prefix","path":path,
            "export":{"identity":identity,"artifact":artifact,"reused":false}})
    };
    checkpoint(prefix(output.durable_prefix().await?, 0, 0))?;
    for (index, f) in functions.iter().enumerate() {
        if *cancel.borrow() {
            break;
        }
        if let Some(prior) = partial.as_mut()
            && let Some(record) = prior.success(index, f).await
        {
            output.append(&record).await?;
            reused += 1;
            succeeded += 1;
            checkpoint(prefix(output.durable_prefix().await?, succeeded, failed))?;
            continue;
        }
        let result = request(
            lease,
            Method::GET,
            "/decompile_function",
            &[
                ("program", name),
                ("address", &f.selector),
                ("timeout", &timeout_string),
            ],
            None,
            Duration::from_secs(timeout + 15),
        )
        .await;
        let record = match result {
            Ok(v)
                if v["name"].as_str() == Some(&f.name)
                    && v["address"].as_str() == Some(&f.address)
                    && v["decompiled"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty()) =>
            {
                succeeded += 1;
                json!({"event":"function","address":f.selector,"name":f.name,"status":"succeeded","c":v["decompiled"]})
            }
            Ok(_) => {
                failed += 1;
                json!({"event":"function","address":f.selector,"name":f.name,"status":"failed","error":"Native result identity or C output invalid"})
            }
            Err(EngineError::Rejected(e) | EngineError::CallerRejected(e)) if lease.confirmed() => {
                failed += 1;
                json!({"event":"function","address":f.selector,"name":f.name,"status":"failed","error":e.chars().take(1024).collect::<String>()})
            }
            Err(EngineError::OutcomeUnknown) => {
                unknown = 1;
                break;
            }
            Err(e) => return Err(e),
        };
        output.append(&record).await?;
        checkpoint(prefix(output.durable_prefix().await?, succeeded, failed))?;
    }
    // The native function count can include objects not enumerated by the
    // listing API. Report this explicitly; do not silently claim coverage.
    let not_attempted = count - succeeded - failed - unknown;
    let complete = (count as u64).checked_add(external) == Some(reported)
        && failed == 0
        && not_attempted == 0
        && unknown == 0;
    let mut summary = json!({"event":"summary","listed_functions":count,"native_function_count":reported,
         "succeeded":succeeded,"failed":failed,"complete":complete,
         "external_without_local_body":external,"not_attempted":not_attempted,
        "cancelled":*cancel.borrow()&&not_attempted>0,
        "inventory_sha256":inventory_sha256});
    if reused > 0 {
        summary["reused_functions"] = json!(reused);
    }
    if unknown > 0 {
        summary["unknown"] = json!(unknown);
        summary["interrupted"] = json!(true);
    }
    output.append(&summary).await?;
    let mut manifest = output.publish().await?;
    manifest["coverage"] = summary;
    if complete {
        verify_complete_export(transfers, path, identity, &manifest).await?;
    } else if !transfers.verify_project_output(&manifest, path).await? {
        return Err(EngineError::Rejected(
            "Published C artifact readback differs".into(),
        ));
    }
    manifest["readback_verified"] = json!(true);
    Ok(ExportOutcome {
        manifest,
        interrupted: unknown > 0,
    })
}
