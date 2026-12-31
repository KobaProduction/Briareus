//! Read NUL-delimited git diff paths and return only the selected workflow
//! candidates. The candidate group limits test scope, not deployment ownership.
use anyhow::{Context, Result, ensure};
use briareus_compose::audit::{Owner, ci, owners};
use std::{
    collections::BTreeMap,
    env,
    io::{self, Read},
};

fn select<'a>(
    graph: &BTreeMap<String, Owner>,
    parent: &str,
    candidates: &'a [String],
    paths: &[&str],
) -> Result<Vec<&'a str>> {
    let mut selected = Vec::new();
    for id in candidates {
        let key = format!("{parent}/{id}");
        let owner = graph
            .get(&key)
            .with_context(|| format!("Unknown Hand: {key}"))?;
        if paths.is_empty()
            || paths
                .iter()
                .any(|p| ci::affected(owner, p) || workflow_input(p))
        {
            selected.push(id.as_str());
        }
    }
    Ok(selected)
}

fn workflow_input(path: &str) -> bool {
    path.starts_with(".github/workflows/")
        || path.starts_with(".github/actions/")
        || path.starts_with("scripts/compose-native/")
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    ensure!(args.len() >= 2, "expected directory and candidates");
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let paths = input.split_terminator('\0').collect::<Vec<_>>();
    let graph = owners(&env::current_dir()?)?;
    let selected = select(&graph, &args[0], &args[1..], &paths)?;
    println!("{}", serde_json::to_string(&selected)?);
    Ok(())
}
