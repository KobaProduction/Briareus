use anyhow::{Context, Result};
use briareus_compose::{
    coolify_model, materialize, render, resolve, validate, validate_with_docker,
};
use std::{
    io::{self, Read},
    path::Path,
};

const USAGE: &str = "Use --foundation-check [root], --check [root], --write [root], --validate, --validate-docker, resolve ROOT PATH, render ROOT PATH, transform or audit ROOT SNAPSHOT BASE HEAD [--require-complete] [--suggest-watch-paths]";

#[derive(Debug, PartialEq, Eq)]
enum Root<'a> {
    Current,
    Explicit(&'a str),
}

impl Root<'_> {
    fn with_path<T>(self, operation: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        match self {
            Self::Current => operation(&std::env::current_dir()?),
            Self::Explicit(path) => operation(Path::new(path)),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Audit<'a> {
    root: &'a str,
    snapshot: &'a str,
    base: &'a str,
    head: &'a str,
    options: AuditOptions,
}
#[derive(Default, Debug, PartialEq, Eq)]
struct AuditOptions {
    strict: bool,
    suggest: bool,
    profiles: Option<String>,
}

fn audit_options(flags: &[String]) -> Option<AuditOptions> {
    let mut options = AuditOptions::default();
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        if flag == "--watch-profiles" {
            if options.profiles.is_some() {
                return None;
            }
            options.profiles = Some(flags.next()?.clone());
            continue;
        }
        set_audit_flag(&mut options, flag)?;
    }
    Some(options)
}

fn set_audit_flag(options: &mut AuditOptions, flag: &str) -> Option<()> {
    let slot = match flag {
        "--require-complete" => &mut options.strict,
        "--suggest-watch-paths" => &mut options.suggest,
        _ => return None,
    };
    if *slot {
        return None;
    }
    *slot = true;
    Some(())
}

#[derive(Debug, PartialEq, Eq)]
enum Catalog<'a> {
    Check(Root<'a>),
    Foundation(Root<'a>),
    Export(Root<'a>, &'a str),
}

#[derive(Debug, PartialEq, Eq)]
enum Inspect<'a> {
    Resolve(&'a str, &'a str),
    Render(&'a str, &'a str),
    Transform,
}

#[derive(Debug, PartialEq, Eq)]
enum Validation {
    Portable,
    Docker,
}

#[derive(Debug, PartialEq, Eq)]
enum Plan<'a> {
    Audit(Audit<'a>),
    Catalog(Catalog<'a>),
    Inspect(Inspect<'a>),
    Validate(Validation),
    Materialize { root: Root<'a>, check: bool },
}

fn optional_root(operands: &[String]) -> Option<Root<'_>> {
    match operands {
        [] => Some(Root::Current),
        [root] => Some(Root::Explicit(root)),
        _ => None,
    }
}

fn audit_plan(operands: &[String]) -> Option<Audit<'_>> {
    let [root, snapshot, base, head, flags @ ..] = operands else {
        return None;
    };
    Some(Audit {
        root,
        snapshot,
        base,
        head,
        options: audit_options(flags)?,
    })
}

fn catalog_plan<'a>(name: &str, operands: &'a [String]) -> Option<Catalog<'a>> {
    match (name, operands) {
        ("--catalog-check", operands) => optional_root(operands).map(Catalog::Check),
        ("--foundation-check", operands) => optional_root(operands).map(Catalog::Foundation),
        ("--catalog-export", [target]) => Some(Catalog::Export(Root::Current, target)),
        ("--catalog-export", [root, target]) => Some(Catalog::Export(Root::Explicit(root), target)),
        _ => None,
    }
}

fn inspect_plan<'a>(name: &str, operands: &'a [String]) -> Option<Inspect<'a>> {
    match (name, operands) {
        ("resolve", [root, path]) => Some(Inspect::Resolve(root, path)),
        ("render", [root, path]) => Some(Inspect::Render(root, path)),
        ("transform", []) => Some(Inspect::Transform),
        _ => None,
    }
}

fn named_plan<'a>(name: &str, operands: &'a [String]) -> Option<Plan<'a>> {
    match name {
        "audit" => audit_plan(operands).map(Plan::Audit),
        "--catalog-check" | "--catalog-export" | "--foundation-check" => {
            catalog_plan(name, operands).map(Plan::Catalog)
        }
        "resolve" | "render" | "transform" => inspect_plan(name, operands).map(Plan::Inspect),
        "--validate" if operands.is_empty() => Some(Plan::Validate(Validation::Portable)),
        "--validate-docker" if operands.is_empty() => Some(Plan::Validate(Validation::Docker)),
        "--check" | "--write" => optional_root(operands).map(|root| Plan::Materialize {
            root,
            check: name == "--check",
        }),
        _ => None,
    }
}

fn command_plan(args: &[String]) -> Result<Plan<'_>> {
    args.split_first()
        .and_then(|(name, operands)| named_plan(name, operands))
        .context(USAGE)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    execute(command_plan(&args)?)
}

fn execute(plan: Plan<'_>) -> Result<()> {
    match plan {
        Plan::Audit(args) => run_audit(args),
        Plan::Catalog(command) => execute_catalog(command),
        Plan::Inspect(command) => execute_inspect(command),
        Plan::Validate(validation) => execute_validation(validation),
        Plan::Materialize { root, check } => execute_materialize(root, check),
    }
}

fn execute_catalog(command: Catalog<'_>) -> Result<()> {
    match command {
        Catalog::Check(root) => root.with_path(briareus_compose::catalog::check).map(|_| ()),
        Catalog::Foundation(root) => {
            root.with_path(briareus_compose::audit::check_foundation_policy)?;
            println!("Hand foundation Watch Paths policy passed.");
            Ok(())
        }
        Catalog::Export(root, target) => {
            root.with_path(|root| briareus_compose::catalog::export(root, Path::new(target)))
        }
    }
}

fn execute_inspect(command: Inspect<'_>) -> Result<()> {
    match command {
        Inspect::Resolve(root, path) => println!("{}", resolve(Path::new(root), Path::new(path))?),
        Inspect::Render(root, path) => print!("{}", render(Path::new(root), Path::new(path))?),
        Inspect::Transform => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input)?;
            println!("{}", coolify_model(serde_json::from_str(&input)?)?);
        }
    }
    Ok(())
}

fn execute_validation(validation: Validation) -> Result<()> {
    match validation {
        Validation::Portable => println!(
            "Portable parser validated {} Compose entrypoints (Docker not required)",
            validate(&std::env::current_dir()?)?
        ),
        Validation::Docker => println!(
            "Docker Compose validated {} entrypoints",
            validate_with_docker(&std::env::current_dir()?)?
        ),
    }
    Ok(())
}

fn execute_materialize(root: Root<'_>, check: bool) -> Result<()> {
    let count = root.with_path(|root| materialize(root, check))?;
    println!("Verified/rendered {count} owned Coolify Compose entrypoints");
    Ok(())
}

fn run_audit(args: Audit<'_>) -> Result<()> {
    let root = Path::new(args.root);
    let changes = briareus_compose::audit::read_changes(root, args.base, args.head)?;
    let source = briareus_compose::audit::owners(root)?;
    let snapshot = serde_json::from_slice(&std::fs::read(args.snapshot)?)?;
    let report = audit_report_for_options(root, snapshot, &source, &changes, &args.options)?;
    print_audit_report(&report, args.options.strict)
}

fn audit_report_for_options(
    root: &Path,
    snapshot: serde_json::Value,
    source: &std::collections::BTreeMap<String, briareus_compose::audit::Owner>,
    changes: &briareus_compose::audit::Changes,
    options: &AuditOptions,
) -> Result<serde_json::Value> {
    let profiles = options.profiles.as_deref().map(read_profile).transpose()?;
    if options.suggest && profiles.is_some() {
        briareus_compose::audit::audit_with_profiles_and_suggestions(
            root, snapshot, source, changes, profiles,
        )
    } else if options.suggest {
        briareus_compose::audit::audit_with_all_watch_suggestions(root, snapshot, source, changes)
    } else {
        briareus_compose::audit::audit_with_profiles(snapshot, source, changes, profiles)
    }
}

fn print_audit_report(report: &serde_json::Value, strict: bool) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(report)?);
    if report["error_count"].as_u64().unwrap_or(1) != 0 {
        std::process::exit(1);
    }
    if strict && report["unverified_count"].as_u64().unwrap_or(1) != 0 {
        std::process::exit(2);
    }
    Ok(())
}

fn read_profile(path: &str) -> Result<serde_json::Value> {
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_plan(args: &[&str], expected: Plan<'_>) {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        assert_eq!(command_plan(&args).unwrap(), expected);
    }

    fn assert_usage(args: &[&str]) {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        assert_eq!(command_plan(&args).unwrap_err().to_string(), USAGE);
    }

    #[test]
    fn foundation_check_accepts_only_an_optional_root() {
        assert_plan(
            &["--foundation-check"],
            Plan::Catalog(Catalog::Foundation(Root::Current)),
        );
        assert_plan(
            &["--foundation-check", "repo"],
            Plan::Catalog(Catalog::Foundation(Root::Explicit("repo"))),
        );
        assert!(
            command_plan(&["--foundation-check".into(), "repo".into(), "extra".into()]).is_err()
        );
    }

    fn expected_audit(strict: bool) -> Plan<'static> {
        Plan::Audit(Audit {
            root: "my root",
            snapshot: "source.json",
            base: "base",
            head: "head",
            options: AuditOptions {
                strict,
                suggest: false,
                profiles: None,
            },
        })
    }

    #[test]
    fn audit_preserves_argv_and_exact_optional_flag() {
        assert_plan(
            &["audit", "my root", "source.json", "base", "head"],
            expected_audit(false),
        );
        assert_plan(
            &[
                "audit",
                "my root",
                "source.json",
                "base",
                "head",
                "--require-complete",
            ],
            expected_audit(true),
        );
    }

    #[test]
    fn audit_suggestions_can_be_combined_with_strict() {
        let args = "audit r s b h --suggest-watch-paths --require-complete"
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let Plan::Audit(plan) = command_plan(&args).unwrap() else {
            panic!("expected audit");
        };
        assert!(plan.options.strict && plan.options.suggest);
        let duplicate = ["--suggest-watch-paths"; 2].map(str::to_owned);
        assert!(audit_options(&duplicate).is_none());
    }

    #[test]
    fn catalog_keeps_root_optional_but_export_target_required() {
        let check = |root| Plan::Catalog(Catalog::Check(root));
        let export = |root| Plan::Catalog(Catalog::Export(root, "target"));
        assert_plan(&["--catalog-check"], check(Root::Current));
        assert_plan(&["--catalog-check", "repo"], check(Root::Explicit("repo")));
        assert_plan(&["--catalog-export", "target"], export(Root::Current));
        assert_plan(
            &["--catalog-export", "repo", "target"],
            export(Root::Explicit("repo")),
        );
    }

    #[test]
    fn inspect_keeps_operation_and_raw_path_arguments() {
        assert_plan(
            &["resolve", "a b", "--relative"],
            Plan::Inspect(Inspect::Resolve("a b", "--relative")),
        );
        assert_plan(
            &["render", "a b", "--relative"],
            Plan::Inspect(Inspect::Render("a b", "--relative")),
        );
        assert_plan(&["transform"], Plan::Inspect(Inspect::Transform));
    }

    #[test]
    fn portable_and_docker_are_distinct_argv_plans() {
        assert_plan(&["--validate"], Plan::Validate(Validation::Portable));
        assert_plan(&["--validate-docker"], Plan::Validate(Validation::Docker));
    }

    #[test]
    fn check_and_write_distinguish_empty_explicit_root_from_cwd() {
        for (name, check) in [("--check", true), ("--write", false)] {
            assert_plan(
                &[name],
                Plan::Materialize {
                    root: Root::Current,
                    check,
                },
            );
            assert_plan(
                &[name, ""],
                Plan::Materialize {
                    root: Root::Explicit(""),
                    check,
                },
            );
        }
    }

    const INVALID_ARGV: &[&[&str]] = &[
        &[],
        &["--help"],
        &["audit", "r", "s", "b"],
        &["audit", "r", "s", "b", "h", "--other"],
        &["audit", "r", "s", "b", "h", "--require-complete", "extra"],
        &["--catalog-check", "root", "extra"],
        &["--catalog-export"],
        &["--catalog-export", "root", "target", "extra"],
        &["resolve", "root"],
        &["render", "root", "path", "extra"],
        &["transform", "extra"],
        &["--validate", "root"],
        &["--validate-docker", "root"],
        &["--check", "root", "extra"],
        &["--write", "root", "extra"],
    ];

    #[test]
    fn unsupported_argv_forms_keep_the_same_usage() {
        for args in INVALID_ARGV {
            assert_usage(args);
        }
    }
}
