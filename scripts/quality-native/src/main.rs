use anyhow::{Result, bail};
use briareus_quality::{Backend, Mode, hook_paths, native_checks, require_receipt, root, validate};
use briareus_quality::{ci_plan, marketplace, native_validation, rust_structure};
use std::io::Read;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let root = root()?;
    if let Some(first) = args.first() {
        match first.as_str() {
            "--ci-plan" => {
                return ci_plan::emit(&root, &args[1..]);
            }
            "--marketplace" => {
                if args.len() != 1 {
                    bail!("--marketplace takes no arguments");
                }
                marketplace::update(&root, false)?;
                return Ok(());
            }
            "--marketplace-check" => {
                if args.len() != 1 {
                    bail!("--marketplace-check takes no arguments");
                }
                marketplace::update(&root, true)?;
                return Ok(());
            }
            "--check-docs" => {
                if args.len() != 1 {
                    bail!("--check-docs takes no arguments");
                }
                return native_validation::check_docs(&root);
            }
            "--validate-locks" => {
                if args.len() != 1 {
                    bail!("--validate-locks takes no arguments");
                }
                return native_validation::validate_locks(&root);
            }
            "--rust-structure-report" => {
                if args.len() != 1 {
                    bail!("--rust-structure-report takes no arguments");
                }
                return rust_structure::report(&root);
            }
            "--rust-structure-baseline" => {
                if args.len() != 1 {
                    bail!("--rust-structure-baseline takes no arguments");
                }
                return rust_structure::emit_baseline(&root);
            }
            "--rust-structure-check" => {
                if args.len() != 1 {
                    bail!("--rust-structure-check takes no arguments");
                }
                return rust_structure::check(&root);
            }
            "--native-only" => {
                if args.len() != 2 {
                    bail!("--native-only requires one Cargo.toml path")
                }
                native_checks(&root, &args[1])?;
                println!("Native component checks passed; no aggregate release receipt issued.");
                return Ok(());
            }
            _ => {}
        }
    }
    let mut mode = Mode::All;
    let mut tests = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--all" => mode = Mode::All,
            "--tests" => tests = true,
            "--mode" => {
                mode = match iter.next().map(String::as_str) {
                    Some("all") => Mode::All,
                    Some("staged") => Mode::Staged,
                    Some("push") => Mode::Push,
                    _ => bail!("Invalid quality gate mode"),
                }
            }
            _ => bail!("Unknown argument {arg}"),
        }
    }
    let backend = Backend::parse(
        &std::env::var("BRIAREUS_TEST_DATABASE_BACKEND").unwrap_or_else(|_| "sqlite".into()),
    )?;
    if mode == Mode::All {
        validate(&root, backend, tests)?;
        println!(
            "Native quality gate: {} checks passed{}",
            backend.name(),
            if tests {
                " (aggregate receipt)"
            } else {
                " (static only)"
            }
        );
    } else {
        if tests {
            bail!("Run --all --tests before the Git hook")
        }
        let mut input = String::new();
        if mode == Mode::Push {
            std::io::stdin().read_to_string(&mut input)?;
        }
        if !hook_paths(&root, mode, &input)?.is_empty() {
            require_receipt(&root, backend)?;
        }
        println!("Native Git quality gate accepted.");
    }
    Ok(())
}
