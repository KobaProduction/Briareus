//! Compact index of verified, successful C records in a prior incomplete
//! artifact. Never load an entire module's C into RAM or trust caller paths.
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader};

use crate::{engine::EngineError, project_export::Function, transfer::Transfers};

const MAX_LINE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Row {
    offset: u64,
    length: usize,
    digest: [u8; 32],
}

pub(crate) struct PartialCheckpoint {
    file: tokio::fs::File,
    rows: Vec<Option<Row>>,
}

fn invalid() -> EngineError {
    EngineError::InvalidResponse
}

fn valid_success(value: &Value, f: &Function) -> bool {
    value["event"] == "function"
        && value["address"] == f.selector
        && value["name"] == f.name
        && value["status"] == "succeeded"
        && value["c"].as_str().is_some_and(|s| !s.trim().is_empty())
}

pub(crate) struct ResumeInput<'a> {
    pub previous: &'a Value,
    pub identity: &'a Value,
    pub path: &'a str,
    pub functions: &'a [Function],
    pub inventory_sha256: &'a str,
}

struct ResumeScan {
    rows: Vec<Option<Row>>,
    hash: Sha256,
    offset: u64,
    index: usize,
    success: usize,
    failures: usize,
    summary: bool,
    prefix: bool,
}

fn valid_failed(value: &Value, f: &Function) -> bool {
    value["event"] == "function"
        && value["address"] == f.selector
        && value["name"] == f.name
        && value["status"] == "failed"
}
impl ResumeScan {
    fn new(size: usize, prefix: bool) -> Self {
        Self {
            rows: vec![None; size],
            hash: Sha256::new(),
            offset: 0,
            index: 0,
            success: 0,
            failures: 0,
            summary: false,
            prefix,
        }
    }

    fn header(&self, value: &Value, input: &ResumeInput<'_>) -> Result<(), EngineError> {
        if value["event"] != "program"
            || value["identity"] != *input.identity
            || value["inventory_sha256"] != input.inventory_sha256
            || value["listed_functions"].as_u64() != Some(input.functions.len() as u64)
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn summary(
        &mut self,
        value: &Value,
        coverage: &Value,
        count: usize,
    ) -> Result<(), EngineError> {
        if self.prefix || value != coverage || !self.counts(coverage, count) {
            return Err(invalid());
        }
        self.summary = true;
        Ok(())
    }

    fn function(
        &mut self,
        value: &Value,
        input: &ResumeInput<'_>,
        bytes: &[u8],
    ) -> Result<(), EngineError> {
        let f = input.functions.get(self.index).ok_or_else(invalid)?;
        if valid_success(value, f) {
            self.rows[self.index] = Some(Row {
                offset: self.offset,
                length: bytes.len(),
                digest: Sha256::digest(bytes).into(),
            });
            self.success += 1;
        } else if valid_failed(value, f) {
            self.failures += 1;
        } else {
            return Err(invalid());
        }
        self.index += 1;
        Ok(())
    }

    fn counts(&self, coverage: &Value, count: usize) -> bool {
        coverage["succeeded"].as_u64() == Some(self.success as u64)
            && coverage["failed"].as_u64() == Some(self.failures as u64)
            && coverage["not_attempted"]
                .as_u64()
                .and_then(|n| n.checked_add(coverage["unknown"].as_u64().unwrap_or(0)))
                == Some((count - self.index) as u64)
    }

    fn accept(&mut self, bytes: &[u8], input: &ResumeInput<'_>) -> Result<(), EngineError> {
        self.hash.update(bytes);
        let value: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        let coverage = &input.previous["artifact"]["coverage"];
        if self.offset == 0 {
            self.header(&value, input)?;
        } else if value["event"] == "summary" {
            self.summary(&value, coverage, input.functions.len())?;
        } else {
            self.function(&value, input, bytes)?;
        }
        self.offset += bytes.len() as u64;
        Ok(())
    }

    fn verify_digest(&self, artifact: &Value) -> Result<(), EngineError> {
        if artifact["sha256"].as_str() != Some(&format!("{:x}", self.hash.clone().finalize())) {
            return Err(invalid());
        }
        Ok(())
    }

    async fn finalize(
        &self,
        reader: &mut BufReader<tokio::fs::File>,
        input: &ResumeInput<'_>,
    ) -> Result<(), EngineError> {
        let artifact = &input.previous["artifact"];
        let coverage = &artifact["coverage"];
        let mut extra = [0u8; 1];
        if (!self.prefix
            && (!self.summary || reader.read(&mut extra).await.map_err(|_| invalid())? != 0))
            || (self.prefix && !self.counts(coverage, input.functions.len()))
        {
            return Err(invalid());
        }
        self.verify_digest(artifact)
    }
}

fn resume_contract(input: &ResumeInput<'_>) -> Result<(u64, bool), EngineError> {
    let artifact = &input.previous["artifact"];
    let coverage = &artifact["coverage"];
    if input.identity["resume_identity_verified"] != true
        || input.previous["identity"] != *input.identity
        || coverage["inventory_sha256"] != input.inventory_sha256
        || coverage["complete"] != false
        || coverage["listed_functions"].as_u64() != Some(input.functions.len() as u64)
    {
        return Err(invalid());
    }
    Ok((
        artifact["size_bytes"].as_u64().ok_or_else(invalid)?,
        artifact["durable_prefix"] == true,
    ))
}

async fn read_resume_row(
    reader: &mut BufReader<tokio::fs::File>,
    remaining: u64,
) -> Result<Vec<u8>, EngineError> {
    let mut bytes = Vec::new();
    let n = reader
        .take((MAX_LINE + 1).min(remaining))
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|_| invalid())?;
    if n == 0 || n as u64 > MAX_LINE || bytes.last() != Some(&b'\n') || n as u64 > remaining {
        return Err(invalid());
    }
    Ok(bytes)
}
impl PartialCheckpoint {
    pub(crate) async fn load(
        transfers: &Transfers,
        input: ResumeInput<'_>,
    ) -> Result<Self, EngineError> {
        let (expected_size, prefix) = resume_contract(&input)?;
        let mut reader = BufReader::new(
            transfers.open_project_checkpoint(&input.previous["artifact"], input.path)?,
        );
        let mut scan = ResumeScan::new(input.functions.len(), prefix);
        while scan.offset < expected_size {
            let bytes = read_resume_row(&mut reader, expected_size - scan.offset).await?;
            if scan.summary {
                return Err(invalid());
            }
            scan.accept(&bytes, &input)?;
        }
        scan.finalize(&mut reader, &input).await?;
        Ok(Self {
            file: reader.into_inner(),
            rows: scan.rows,
        })
    }

    /// Recheck each record on the same descriptor. A concurrent modification
    /// cannot turn altered bytes into trusted C; simply regenerate that row.
    pub(crate) async fn success(&mut self, index: usize, f: &Function) -> Option<Value> {
        let row = (*self.rows.get(index)?)?;
        self.file
            .seek(std::io::SeekFrom::Start(row.offset))
            .await
            .ok()?;
        let mut bytes = vec![0; row.length];
        self.file.read_exact(&mut bytes).await.ok()?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != row.digest {
            return None;
        }
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        valid_success(&value, f).then_some(value)
    }
}
