//! Explicit local V1 stack operations and isolated local ZITADEL bootstrap.
use anyhow::{Context, Result, bail, ensure};
use briareus_local::{
    identity,
    local::{HostRunner, Local},
};
use std::path::{Path, PathBuf};

fn main() {
    if let Err(error) = run() {
        eprintln!("briareus-local: {error:#}");
        std::process::exit(1);
    }
}
fn run() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let local = Local::open(root, HostRunner::new(root))?;
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (action, names) = if let Some((action, names)) = arguments.split_first() {
        (action.as_str(), names)
    } else {
        ("status", &[][..])
    };
    match action {
        "init" => {
            ensure!(names.is_empty(), "init does not accept service names");
            local.init()
        }
        "dependencies" => {
            ensure!(
                names.is_empty(),
                "dependencies does not accept service names"
            );
            local.start_dependencies()
        }
        "identity-bootstrap" => {
            ensure!(
                names.is_empty(),
                "identity-bootstrap does not accept service names"
            );
            local.bootstrap_identity()
        }
        "identity-test" => {
            ensure!(
                names.is_empty(),
                "identity-test does not accept service names"
            );
            local.start_identity_fixture()
        }
        "build" => local.build(names),
        "up" => local.start(names),
        "stop" => local.stop(names),
        "config" => local.validate(names),
        "status" => {
            ensure!(names.is_empty(), "status does not accept service names");
            local.status()
        }
        "zitadel-bootstrap" => {
            let mut issuer = "http://auth.briareus.localhost:18081".to_string();
            let mut public = "http://localhost:18080".to_string();
            let mut state: Option<PathBuf> = None;
            let mut i = 0;
            while i < names.len() {
                let flag = &names[i];
                i += 1;
                let value = names
                    .get(i)
                    .context("Local bootstrap flag requires an argument")?;
                match flag.as_str() {
                    "--issuer" => issuer.clone_from(value),
                    "--public-url" => public.clone_from(value),
                    "--state-dir" => state = Some(PathBuf::from(value)),
                    _ => bail!("Unknown local identity option: {flag}"),
                }
                i += 1;
            }
            let dir = state.unwrap_or(local.state.clone());
            // Avoid initiating a bootstrap against a provider state outside the
            // ignored local development area (even if issuer is loopback-only).
            ensure!(
                dir.is_absolute()
                    && dir.starts_with(local.root.join(".local"))
                    && !dir
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir)),
                "Identity state must remain under ignored local .local directory"
            );
            identity::bootstrap(&dir, &issuer, &public)
        }
        _ => bail!(
            "Use one of: status, init, dependencies, identity-bootstrap, identity-test, build, up, stop, config, zitadel-bootstrap"
        ),
    }
}
