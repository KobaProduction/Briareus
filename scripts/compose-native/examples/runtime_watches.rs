//! Emit a reviewable proposal only. No live credentials or Coolify writes.
use anyhow::{Context, Result};
use briareus_compose::audit::{
    owners,
    watch::{Profile, Rules},
};
use std::{collections::BTreeMap, env};

fn main() -> Result<()> {
    let root = env::current_dir()?;
    let mut proposal = BTreeMap::new();
    for (name, owner) in owners(&root)? {
        if !root.join(&name).join("Dockerfile").is_file() {
            continue;
        }
        let rules = Rules::from_owner(&owner, Profile::Runtime)
            .with_context(|| format!("Unsupported runtime inputs for {name}"))?;
        proposal.insert(name, rules.text());
    }
    anyhow::ensure!(!proposal.is_empty(), "No source-built services found");
    println!("{}", serde_json::to_string_pretty(&proposal)?);
    Ok(())
}
