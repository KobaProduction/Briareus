//! Explicit local V1 stack operations and isolated local ZITADEL bootstrap.
use anyhow::{Context, Result, bail, ensure};
use briareus_local::{
    identity,
    local::{HostRunner, Local},
};
use std::path::{Path, PathBuf};

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum Action<'a> {
    Init,
    Dependencies,
    IdentityBootstrap,
    IdentityTest,
    Build(&'a [String]),
    Up(&'a [String]),
    Stop(&'a [String]),
    Config(&'a [String]),
    Status,
    ZitadelBootstrap(BootstrapOptions),
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct BootstrapOptions {
    issuer: String,
    public: String,
    state: Option<PathBuf>,
}

const USAGE: &str = "Use one of: status, init, dependencies, identity-bootstrap, identity-test, build, up, stop, config, zitadel-bootstrap";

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
    execute(&local, action_plan(&arguments)?)
}

fn action_plan(arguments: &[String]) -> Result<Action<'_>> {
    let (action, names) = arguments
        .split_first()
        .map_or(("status", &[][..]), |(action, names)| {
            (action.as_str(), names)
        });
    match action {
        "init" => without_names(action, names, Action::Init),
        "dependencies" => without_names(action, names, Action::Dependencies),
        "identity-bootstrap" => without_names(action, names, Action::IdentityBootstrap),
        "identity-test" => without_names(action, names, Action::IdentityTest),
        "build" => Ok(Action::Build(names)),
        "up" => Ok(Action::Up(names)),
        "stop" => Ok(Action::Stop(names)),
        "config" => Ok(Action::Config(names)),
        "status" => without_names(action, names, Action::Status),
        "zitadel-bootstrap" => bootstrap_options(names).map(Action::ZitadelBootstrap),
        _ => bail!(USAGE),
    }
}

fn without_names<'a>(action: &str, names: &[String], plan: Action<'a>) -> Result<Action<'a>> {
    ensure!(names.is_empty(), "{action} does not accept service names");
    Ok(plan)
}

fn default_bootstrap_options() -> BootstrapOptions {
    BootstrapOptions {
        issuer: "http://auth.briareus.localhost:18081".to_string(),
        public: "http://localhost:18080".to_string(),
        state: None,
    }
}

fn bootstrap_options(args: &[String]) -> Result<BootstrapOptions> {
    let mut options = default_bootstrap_options();
    for pair in args.chunks(2) {
        let flag = &pair[0];
        let value = pair
            .get(1)
            .context("Local bootstrap flag requires an argument")?;
        match flag.as_str() {
            "--issuer" => options.issuer.clone_from(value),
            "--public-url" => options.public.clone_from(value),
            "--state-dir" => options.state = Some(PathBuf::from(value)),
            _ => bail!("Unknown local identity option: {flag}"),
        }
    }
    Ok(options)
}

fn execute(local: &Local<HostRunner>, action: Action<'_>) -> Result<()> {
    match action {
        Action::Init => local.init(),
        Action::Dependencies => local.start_dependencies(),
        Action::IdentityBootstrap => local.bootstrap_identity(),
        Action::IdentityTest => local.start_identity_fixture(),
        Action::Build(names) => local.build(names),
        Action::Up(names) => local.start(names),
        Action::Stop(names) => local.stop(names),
        Action::Config(names) => local.validate(names),
        Action::Status => local.status(),
        Action::ZitadelBootstrap(options) => execute_bootstrap(local, options),
    }
}

fn execute_bootstrap(local: &Local<HostRunner>, options: BootstrapOptions) -> Result<()> {
    let BootstrapOptions {
        issuer,
        public,
        state,
    } = options;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_string()).collect()
    }

    fn assert_plan(args: &[&str], want: Action<'_>) {
        assert_eq!(action_plan(&argv(args)).unwrap(), want);
    }

    fn assert_error(args: &[&str], want: &str) {
        assert_eq!(action_plan(&argv(args)).unwrap_err().to_string(), want);
    }

    #[test]
    fn default_and_no_service_commands_choose_distinct_actions() {
        assert_plan(&[], Action::Status);
        assert_plan(&["status"], Action::Status);
        assert_plan(&["init"], Action::Init);
        assert_plan(&["dependencies"], Action::Dependencies);
        assert_plan(&["identity-bootstrap"], Action::IdentityBootstrap);
        assert_plan(&["identity-test"], Action::IdentityTest);
    }

    #[test]
    fn no_service_commands_keep_exact_operand_errors() {
        for (command, error) in [
            ("init", "init does not accept service names"),
            ("dependencies", "dependencies does not accept service names"),
            (
                "identity-bootstrap",
                "identity-bootstrap does not accept service names",
            ),
            (
                "identity-test",
                "identity-test does not accept service names",
            ),
            ("status", "status does not accept service names"),
        ] {
            assert_error(&[command, ""], error);
        }
    }

    #[test]
    fn service_selectors_pass_through_unchanged_including_empty_lists() {
        let names = argv(&["a b", "--literal", "a b"]);
        assert_plan(&["build", "a b", "--literal", "a b"], Action::Build(&names));
        assert_plan(&["up", "a b", "--literal", "a b"], Action::Up(&names));
        assert_plan(&["stop", "a b", "--literal", "a b"], Action::Stop(&names));
        assert_plan(
            &["config", "a b", "--literal", "a b"],
            Action::Config(&names),
        );
        assert_plan(&["build"], Action::Build(&[]));
        assert_plan(&["up"], Action::Up(&[]));
        assert_plan(&["stop"], Action::Stop(&[]));
        assert_plan(&["config"], Action::Config(&[]));
    }

    #[test]
    fn bootstrap_defaults_are_exact_and_do_not_evaluate_local_state() {
        assert_plan(
            &["zitadel-bootstrap"],
            Action::ZitadelBootstrap(BootstrapOptions {
                issuer: "http://auth.briareus.localhost:18081".to_string(),
                public: "http://localhost:18080".to_string(),
                state: None,
            }),
        );
    }

    const REPEATED_BOOTSTRAP_ARGS: &[&str] = &[
        "--issuer",
        "old",
        "--public-url",
        "inert public",
        "--state-dir",
        "old state",
        "--issuer",
        "--literal",
        "--state-dir",
        "raw path",
    ];

    #[test]
    fn bootstrap_takes_raw_values_and_last_flag_wins() {
        let args = argv(REPEATED_BOOTSTRAP_ARGS);
        let want = BootstrapOptions {
            issuer: "--literal".into(),
            public: "inert public".into(),
            state: Some(PathBuf::from("raw path")),
        };
        assert_eq!(bootstrap_options(&args).unwrap(), want);
    }

    #[test]
    fn bootstrap_missing_value_precedes_an_unknown_option() {
        let missing = "Local bootstrap flag requires an argument";
        assert_error(&["zitadel-bootstrap", "--unknown"], missing);
        assert_error(
            &["zitadel-bootstrap", "--issuer", "inert", "--public-url"],
            missing,
        );
        assert_error(
            &["zitadel-bootstrap", "--unknown", "inert"],
            "Unknown local identity option: --unknown",
        );
    }

    #[test]
    fn unknown_actions_keep_exact_usage() {
        assert_error(&["up-more", "service"], USAGE);
        assert_error(&[""], USAGE);
    }
}
