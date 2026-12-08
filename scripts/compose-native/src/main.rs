use anyhow::{Result, bail};
use briareus_compose::{
    coolify_model, materialize, render, resolve, validate, validate_with_docker,
};
use std::{
    io::{self, Read},
    path::Path,
};
fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command, root, snapshot, base, head, strict]
            if command == "audit" && strict == "--require-complete" =>
        {
            run_audit(root, snapshot, base, head, true)?;
        }
        [command, root, snapshot, base, head] if command == "audit" => {
            run_audit(root, snapshot, base, head, false)?;
        }
        [command] if command == "--catalog-check" => {
            briareus_compose::catalog::check(&std::env::current_dir()?)?;
        }
        [command, root] if command == "--catalog-check" => {
            briareus_compose::catalog::check(Path::new(root))?;
        }
        [command, target] if command == "--catalog-export" => {
            briareus_compose::catalog::export(&std::env::current_dir()?, Path::new(target))?;
        }
        [command, root, target] if command == "--catalog-export" => {
            briareus_compose::catalog::export(Path::new(root), Path::new(target))?;
        }
        [command, root, path] if command == "resolve" => {
            println!("{}", resolve(Path::new(root), Path::new(path))?)
        }
        [command, root, path] if command == "render" => {
            print!("{}", render(Path::new(root), Path::new(path))?)
        }
        [command] if command == "transform" => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input)?;
            println!("{}", coolify_model(serde_json::from_str(&input)?)?);
        }
        [command] if command == "--validate" => {
            println!(
                "Portable parser validated {} Compose entrypoints (Docker not required)",
                validate(&std::env::current_dir()?)?
            );
        }
        [command] if command == "--validate-docker" => {
            println!(
                "Docker Compose validated {} entrypoints",
                validate_with_docker(&std::env::current_dir()?)?
            );
        }
        [command, root] if command == "--check" || command == "--write" => {
            let count = materialize(Path::new(root), command == "--check")?;
            println!("Verified/rendered {count} owned Coolify Compose entrypoints");
        }
        [command] if command == "--check" || command == "--write" => {
            let count = materialize(&std::env::current_dir()?, command == "--check")?;
            println!("Verified/rendered {count} owned Coolify Compose entrypoints");
        }
        _ => bail!(
            "Use --check [root], --write [root], --validate, --validate-docker, resolve ROOT PATH, render ROOT PATH, transform or audit ROOT SNAPSHOT BASE HEAD [--require-complete]"
        ),
    }
    Ok(())
}

fn run_audit(root: &str, snapshot: &str, base: &str, head: &str, strict: bool) -> Result<()> {
    let root = Path::new(root);
    let changes = briareus_compose::audit::read_changes(root, base, head)?;
    let source = briareus_compose::audit::owners(root)?;
    let snapshot = serde_json::from_slice(&std::fs::read(snapshot)?)?;
    let report = briareus_compose::audit::audit(snapshot, &source, &changes)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if report["error_count"].as_u64().unwrap_or(1) != 0 {
        std::process::exit(1);
    }
    if strict && report["unverified_count"].as_u64().unwrap_or(1) != 0 {
        std::process::exit(2);
    }
    Ok(())
}
