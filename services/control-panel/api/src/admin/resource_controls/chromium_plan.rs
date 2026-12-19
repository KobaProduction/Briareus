//! Canonical update for the four audited Chromium Compose declarations.
use super::model::{CurrentLimits, Limits};
use sha2::{Digest, Sha256};
mod bootstrap;
pub use bootstrap::{ParityEvidence, Seed, seed_unchanged};

const SERVICE: &str = "  provider-chromium:\n";
const OWNER: &str = "    # briareus-resource-controller: v1\n";
const FIELDS: [&str; 4] = ["cpus", "mem_limit", "pids_limit", "shm_size"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Site {
    Tambov,
    Morshansk,
}
impl Site {
    pub fn path(self) -> &'static str {
        match self {
            Self::Tambov => "deploy/tambov/chromium/docker-compose.coolify.yaml",
            Self::Morshansk => "deploy/morshansk/chromium/docker-compose.coolify.yaml",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Source {
    pub site: Site,
    /// Digest for the exact audited preimage with only the four numeric values removed.
    pub approved_shape: [u8; 32],
    /// Latest settings from the source-reading owner, not browser input.
    pub current: CurrentLimits,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    InvalidLimits,
    UnrecognizedSource,
    NoChange,
    UnknownDeclaration,
    DeclarationMismatch,
}

pub fn patch(approved: &Source, old: &str, wanted: &Limits) -> Result<String, Refusal> {
    wanted.validate().map_err(|_| Refusal::InvalidLimits)?;
    let (begin, end) = canonical_range(old, &approved.current)?;
    if shape(old, begin, end) != approved.approved_shape {
        return Err(Refusal::UnrecognizedSource);
    }
    if approved.current == *wanted {
        return Err(Refusal::NoChange);
    }
    Ok(format!(
        "{}{}{}",
        &old[..begin],
        block(&CurrentLimits::from(wanted)),
        &old[end..]
    ))
}

fn canonical_range(old: &str, current: &CurrentLimits) -> Result<(usize, usize), Refusal> {
    current.validate().map_err(|_| Refusal::InvalidLimits)?;
    let (before, after) = service_parts(old)?;
    let Some((top, drop)) = after.split_once(OWNER) else {
        return Err(Refusal::UnrecognizedSource);
    };
    if top
        .lines()
        .any(|line| !line.is_empty() && !line.starts_with("    "))
        || drop.contains(OWNER)
        || !drop.starts_with(&block(current))
    {
        return Err(Refusal::UnrecognizedSource);
    }
    let begin = before.len() + SERVICE.len() + top.len() + OWNER.len();
    Ok((begin, begin + block(current).len()))
}

fn service_parts(old: &str) -> Result<(&str, &str), Refusal> {
    let Some((before, after)) = old.split_once(SERVICE) else {
        return Err(Refusal::UnrecognizedSource);
    };
    if !before.starts_with("services:\n")
        || after.contains(SERVICE)
        || before.contains(OWNER)
        || old.len() > 256_000
    {
        return Err(Refusal::UnrecognizedSource);
    }
    Ok((before, after))
}

fn shape(source: &str, begin: usize, end: usize) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(&source.as_bytes()[..begin]);
    digest.update(b"briareus-four-numeric-values-v1\n");
    digest.update(&source.as_bytes()[end..]);
    digest.finalize().into()
}

/// For offline review by the deployment owner only; this does not approve any source.
pub fn reviewed_shape(
    canonical_source: &str,
    observed: &CurrentLimits,
) -> Result<[u8; 32], Refusal> {
    let (start, end) = canonical_range(canonical_source, observed)?;
    Ok(shape(canonical_source, start, end))
}

fn block(limits: &CurrentLimits) -> String {
    let values = [
        Some(cpu_literal(limits.cpu_millicores)),
        Some(format!("\"{}m\"", limits.memory_mib)),
        limits.pids_limit.compose(),
        Some(format!("\"{}m\"", limits.shm_mib)),
    ];
    FIELDS
        .iter()
        .zip(values)
        .filter_map(|(key, value)| value.map(|v| format!("    {key}: {v}\n")))
        .collect()
}
fn cpu_literal(cores: Option<u32>) -> String {
    cores.map_or_else(
        || "\"0\"".into(),
        |m| format!("\"{}.{:03}\"", m / 1000, m % 1000),
    )
}

#[cfg(test)]
mod tests;
