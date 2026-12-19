//! Offline no-value-change adoption. Evidence must come from the deployment
//! owner, never from a Panel form, cgroup inference, or variable name metadata.
use super::{CurrentLimits, OWNER, Refusal, SERVICE, block, reviewed_shape, service_parts};
use sha2::{Digest, Sha256};

const LEGACY: &str = concat!(
    "    cpus: \"${CHROMIUM_CPU_LIMIT:?}\"\n",
    "    mem_limit: \"${CHROMIUM_MEMORY_LIMIT:?}\"\n",
    "    pids_limit: \"${CHROMIUM_PIDS_LIMIT:?}\"\n",
    "    shm_size: \"${CHROMIUM_SHM_SIZE:?}\"\n",
);

/// Bind the reviewed tracked recipe to the one actually deployed and compare
/// fully resolved legacy declarations with the running Docker declaration.
pub struct ParityEvidence {
    pub reviewed_recipe: [u8; 32],
    pub deployed_recipe: [u8; 32],
    pub resolved: CurrentLimits,
    pub docker_host_config: Option<CurrentLimits>,
}
pub struct Seed {
    pub recipe: String,
    pub pinned_shape: [u8; 32],
}
pub fn seed_unchanged(old: &str, evidence: &ParityEvidence) -> Result<Seed, Refusal> {
    let actual = proven_declaration(old, evidence)?;
    let start = locate(old)?;
    let recipe = format!(
        "{}{}{}{}",
        &old[..start],
        OWNER,
        block(actual),
        &old[start + LEGACY.len()..]
    );
    let pinned_shape = reviewed_shape(&recipe, actual)?;
    Ok(Seed {
        recipe,
        pinned_shape,
    })
}

fn proven_declaration<'a>(
    old: &str,
    evidence: &'a ParityEvidence,
) -> Result<&'a CurrentLimits, Refusal> {
    let sha: [u8; 32] = Sha256::digest(old.as_bytes()).into();
    if sha != evidence.reviewed_recipe || sha != evidence.deployed_recipe {
        return Err(Refusal::UnrecognizedSource);
    }
    let Some(actual) = &evidence.docker_host_config else {
        return Err(Refusal::UnknownDeclaration);
    };
    actual.validate().map_err(|_| Refusal::InvalidLimits)?;
    if actual != &evidence.resolved {
        return Err(Refusal::DeclarationMismatch);
    }
    Ok(actual)
}

fn locate(old: &str) -> Result<usize, Refusal> {
    let (before, after) = service_parts(old)?;
    let Some((top, drop)) = after.split_once(LEGACY) else {
        return Err(Refusal::UnrecognizedSource);
    };
    if top
        .lines()
        .any(|line| !line.is_empty() && !line.starts_with("    "))
        || before.contains(LEGACY)
        || drop.contains(LEGACY)
        || old.contains(OWNER)
    {
        return Err(Refusal::UnrecognizedSource);
    }
    Ok(before.len() + SERVICE.len() + top.len())
}

#[cfg(test)]
mod tests;
