use anyhow::{Result, bail};
use briareus_quality::{Backend, Mode, hook_paths, native_checks, require_receipt, root, validate};
use briareus_quality::{ci_plan, marketplace, native_validation, rust_structure};
use std::io::Read;
use std::path::Path;

type RootCommand = fn(&Path) -> Result<()>;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let root = root()?;
    if let Some(result) = special_command(&root, &args) {
        return result;
    }
    let (mode, tests) = quality_options(&args)?;
    let backend = Backend::parse(
        &std::env::var("BRIAREUS_TEST_DATABASE_BACKEND").unwrap_or_else(|_| "sqlite".into()),
    )?;
    if mode == Mode::All {
        run_all(&root, backend, tests)
    } else {
        run_hook(&root, backend, mode, tests)
    }
}

fn special_command(root: &Path, args: &[String]) -> Option<Result<()>> {
    let (first, rest) = args.split_first()?;
    let command = first.as_str();
    let action: RootCommand = match command {
        "--ci-plan" => return Some(ci_plan::emit(root, rest)),
        "--native-only" => return Some(native_only(root, rest)),
        "--marketplace" => marketplace_update,
        "--marketplace-check" => marketplace_check,
        "--check-docs" => native_validation::check_docs,
        "--validate-locks" => native_validation::validate_locks,
        "--rust-structure-report" => rust_structure::report,
        "--rust-structure-baseline" => rust_structure::emit_baseline,
        "--rust-structure-check" => rust_structure::check,
        _ => return None,
    };
    Some(run_without_options(root, command, rest, action))
}

fn run_without_options(
    root: &Path,
    command: &str,
    rest: &[String],
    action: RootCommand,
) -> Result<()> {
    if !rest.is_empty() {
        bail!("{command} takes no arguments");
    }
    action(root)
}

fn marketplace_update(root: &Path) -> Result<()> {
    marketplace::update(root, false).map(|_| ())
}

fn marketplace_check(root: &Path) -> Result<()> {
    marketplace::update(root, true).map(|_| ())
}

fn native_only(root: &Path, rest: &[String]) -> Result<()> {
    let [manifest] = rest else {
        bail!("--native-only requires one Cargo.toml path");
    };
    native_checks(root, manifest)?;
    println!("Native component checks passed; no aggregate release receipt issued.");
    Ok(())
}

fn quality_options(args: &[String]) -> Result<(Mode, bool)> {
    let mut mode = Mode::All;
    let mut tests = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--all" => mode = Mode::All,
            "--tests" => tests = true,
            "--mode" => mode = parse_mode(iter.next().map(String::as_str))?,
            _ => bail!("Unknown argument {arg}"),
        }
    }
    Ok((mode, tests))
}

fn parse_mode(mode: Option<&str>) -> Result<Mode> {
    match mode {
        Some("all") => Ok(Mode::All),
        Some("staged") => Ok(Mode::Staged),
        Some("push") => Ok(Mode::Push),
        _ => bail!("Invalid quality gate mode"),
    }
}

fn run_all(root: &Path, backend: Backend, tests: bool) -> Result<()> {
    validate(root, backend, tests)?;
    let scope = if tests {
        " (aggregate receipt)"
    } else {
        " (static only)"
    };
    println!(
        "Native quality gate: {} checks passed{scope}",
        backend.name()
    );
    Ok(())
}

fn run_hook(root: &Path, backend: Backend, mode: Mode, tests: bool) -> Result<()> {
    if tests {
        bail!("Run --all --tests separately; Git hooks do not accept --tests");
    }
    let mut input = String::new();
    if mode == Mode::Push {
        std::io::stdin().read_to_string(&mut input)?;
    }
    let paths = hook_paths(root, mode, &input)?;
    if mode == Mode::Push {
        briareus_quality::push_parity::validate(root, &input, &paths)?;
        println!("Native Git pre-push static checks passed; the full suite runs in CI.");
    } else {
        if !paths.is_empty() {
            require_receipt(root, backend)?;
        }
        println!("Native Git quality gate accepted.");
    }
    Ok(())
}
