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

impl PartialCheckpoint {
    pub(crate) async fn load(
        transfers: &Transfers,
        previous: &Value,
        identity: &Value,
        path: &str,
        functions: &[Function],
        inventory_sha256: &str,
    ) -> Result<Self, EngineError> {
        let artifact = &previous["artifact"];
        let coverage = &artifact["coverage"];
        let prefix = artifact["durable_prefix"] == true;
        if identity["resume_identity_verified"] != true
            || previous["identity"] != *identity
            || coverage["inventory_sha256"] != inventory_sha256
            || coverage["complete"] != false
            || coverage["listed_functions"].as_u64() != Some(functions.len() as u64)
        {
            return Err(invalid());
        }
        let expected_size = artifact["size_bytes"].as_u64().ok_or_else(invalid)?;
        let mut reader = BufReader::new(transfers.open_project_checkpoint(artifact, path)?);
        let mut rows = vec![None; functions.len()];
        let mut bytes = Vec::new();
        let mut hash = Sha256::new();
        let mut offset = 0u64;
        let mut index = 0usize;
        let mut success = 0usize;
        let mut failures = 0usize;
        let mut summary = false;
        while offset < expected_size {
            bytes.clear();
            let n = (&mut reader)
                .take((MAX_LINE + 1).min(expected_size - offset))
                .read_until(b'\n', &mut bytes)
                .await
                .map_err(|_| invalid())?;
            if n == 0
                || n as u64 > MAX_LINE
                || bytes.last() != Some(&b'\n')
                || offset + n as u64 > expected_size
                || summary
            {
                return Err(invalid());
            }
            hash.update(&bytes);
            let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            if offset == 0 {
                if value["event"] != "program"
                    || value["identity"] != *identity
                    || value["inventory_sha256"] != inventory_sha256
                    || value["listed_functions"].as_u64() != Some(functions.len() as u64)
                {
                    return Err(invalid());
                }
            } else if value["event"] == "summary" {
                if prefix {
                    return Err(invalid());
                }
                let unknown = coverage["unknown"].as_u64().unwrap_or(0);
                if value != *coverage
                    || coverage["succeeded"].as_u64() != Some(success as u64)
                    || coverage["failed"].as_u64() != Some(failures as u64)
                    || coverage["not_attempted"]
                        .as_u64()
                        .and_then(|n| n.checked_add(unknown))
                        != Some((functions.len() - index) as u64)
                {
                    return Err(invalid());
                }
                summary = true;
            } else {
                let f = functions.get(index).ok_or_else(invalid)?;
                if valid_success(&value, f) {
                    rows[index] = Some(Row {
                        offset,
                        length: n,
                        digest: Sha256::digest(&bytes).into(),
                    });
                    success += 1;
                } else if value["event"] == "function"
                    && value["address"] == f.selector
                    && value["name"] == f.name
                    && value["status"] == "failed"
                {
                    failures += 1;
                } else {
                    return Err(invalid());
                }
                index += 1;
            }
            offset += n as u64;
        }
        let mut extra = [0u8; 1];
        let counts_match = coverage["succeeded"].as_u64() == Some(success as u64)
            && coverage["failed"].as_u64() == Some(failures as u64)
            && coverage["not_attempted"]
                .as_u64()
                .and_then(|n| n.checked_add(coverage["unknown"].as_u64().unwrap_or(0)))
                == Some((functions.len() - index) as u64);
        if (!prefix && (!summary || reader.read(&mut extra).await.map_err(|_| invalid())? != 0))
            || (prefix && !counts_match)
            || artifact["sha256"].as_str() != Some(&format!("{:x}", hash.finalize()))
        {
            return Err(invalid());
        }
        Ok(Self {
            file: reader.into_inner(),
            rows,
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
