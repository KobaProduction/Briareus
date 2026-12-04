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
            "Use --check [root], --write [root], --validate, --validate-docker, resolve ROOT PATH, render ROOT PATH or transform"
        ),
    }
    Ok(())
}
