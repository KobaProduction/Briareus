mod application;
mod depex;
mod graph;
mod import;
mod model;
mod pe;
mod store;

use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, bail, ensure};

use self::{
    application::{
        ProjectRepository, Revision, module_graph, project_annotations, register, summary,
    },
    depex::Phase,
    import::import_workspace,
    model::number,
    store::FileStore,
};

fn revision(args: &[String]) -> Result<Revision> {
    Ok(Revision {
        project_id: args.first().context("missing project ID")?.parse()?,
        revision: args.get(1).context("missing project revision")?.parse()?,
    })
}

pub fn run(args: &[String]) -> Result<()> {
    match args {
        [operation, source, destination, remainder @ ..]
            if operation == "import" && remainder.len() <= 1 =>
        {
            let source = Path::new(source).canonicalize()?;
            let destination = Path::new(destination);
            // The import is read-only with respect to the original workspace.
            let parent = destination
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .canonicalize()?;
            ensure!(
                !parent.starts_with(&source),
                "project store must be outside source workspace"
            );
            let store = FileStore::open(destination)?;
            ensure!(
                !store.root().starts_with(&source),
                "project store overlaps source workspace"
            );
            let project = import_workspace(&source, remainder.first().cloned())?;
            let (reference, stats) = register(&store, &project)?;
            println!(
                "{}",
                serde_json::to_string(&serde_json::json!({"reference":reference,"summary":stats}))?
            );
        }
        [operation, root, id, hash] if operation == "inspect" => {
            let store = FileStore::open_existing(Path::new(root))?;
            let reference = revision(&[id.clone(), hash.clone()])?;
            let project = store.load(&reference)?;
            println!("{}", serde_json::to_string(&summary(&project)?)?);
        }
        [operation, root, id, hash, module, phase, installed @ ..] if operation == "graph" => {
            let store = FileStore::open_existing(Path::new(root))?;
            let project = store.load(&revision(&[id.clone(), hash.clone()])?)?;
            let phase = match phase.as_str() {
                "pei" => Phase::Pei,
                "dxe" => Phase::Dxe,
                "mm" => Phase::Mm,
                _ => bail!("phase must be pei, dxe or mm"),
            };
            let installed = installed
                .iter()
                .map(|g| g.parse())
                .collect::<std::result::Result<BTreeSet<_>, _>>()?;
            println!(
                "{}",
                serde_json::to_string(&module_graph(&project, module, phase, &installed)?)?
            );
        }
        [operation, root, id, hash, program, base] if operation == "annotations" => {
            let store = FileStore::open_existing(Path::new(root))?;
            let project = store.load(&revision(&[id.clone(), hash.clone()])?)?;
            println!(
                "{}",
                serde_json::to_string(&project_annotations(
                    &project,
                    &program.parse()?,
                    number(base)?
                )?)?
            );
        }
        _ => bail!(
            "project import SOURCE STORE [NAMESPACE] | inspect STORE PROJECT REVISION | graph STORE PROJECT REVISION MODULE PHASE [GUID ...] | annotations STORE PROJECT REVISION PROGRAM BASE"
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
