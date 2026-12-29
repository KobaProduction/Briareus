//! Native V1 local stack orchestration. No automatic Docker mutation:
//! only explicit actions can create, build, stop or start local resources.
mod configuration;
mod server_home;
#[cfg(test)]
mod tests;

use crate::identity;
use anyhow::{Context, Result, bail, ensure};
use briareus_compose::{catalog, owner_paths};
use configuration::config_mapping;
pub use configuration::{
    compose_environment, ensure_dependency_environment, ensure_deployment_environment,
    preserve_configuration, runtime_values, validate_inputs,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const PROJECT_PREFIX: &str = "briareus-v1";
pub trait Runner {
    fn run(&self, args: &[String], additions: &[(&str, &str)]) -> Result<()>;
    fn output(&self, args: &[String]) -> Result<String>;
    fn success(&self, args: &[String]) -> Result<bool>;
}
pub struct HostRunner {
    root: PathBuf,
}
impl HostRunner {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }
    fn command(&self, args: &[String]) -> Result<Command> {
        let (program, rest) = args.split_first().context("Empty local command")?;
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.root).args(rest);
        Ok(cmd)
    }
}
impl Runner for HostRunner {
    fn run(&self, args: &[String], additions: &[(&str, &str)]) -> Result<()> {
        let mut command = self.command(args)?;
        for (key, value) in additions {
            command.env(key, value);
        }
        let status = command.status()?;
        ensure!(status.success(), "Local command failed (status {status})");
        Ok(())
    }
    fn output(&self, args: &[String]) -> Result<String> {
        let output = self.command(args)?.output()?;
        ensure!(output.status.success(), "Local diagnostic command failed");
        Ok(String::from_utf8(output.stdout)?)
    }
    fn success(&self, args: &[String]) -> Result<bool> {
        Ok(self
            .command(args)?
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success())
    }
}
fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).into()).collect()
}
#[derive(Clone, Debug)]
pub struct LocalService {
    pub name: String,
    pub compose: PathBuf,
    pub fixture: bool,
}
impl LocalService {
    pub fn new(name: &str, compose: PathBuf) -> Self {
        Self {
            name: name.into(),
            compose,
            fixture: false,
        }
    }
}
pub struct Local<R: Runner> {
    pub root: PathBuf,
    pub state: PathBuf,
    pub config: Value,
    pub runner: R,
}
impl<R: Runner> Local<R> {
    pub fn available(&self) -> Result<Vec<LocalService>> {
        let mut services = catalog::services(&self.root)?
            .into_iter()
            .map(|item| LocalService::new(&item.name, self.root.join(item.directory)))
            .collect::<Vec<_>>();
        for compose in owner_paths(&self.root.join("tests/fixtures"))? {
            let dir = compose.parent().context("Missing fixture owner")?;
            let name = if dir.file_name().is_some_and(|s| s == "zitadel") {
                "identity-test".into()
            } else {
                dir.file_name().unwrap().to_string_lossy().to_string()
            };
            services.push(LocalService {
                name,
                compose,
                fixture: true,
            });
        }
        Ok(services)
    }
    pub fn selected(&self, names: &[String]) -> Result<Vec<LocalService>> {
        let available = self.available()?;
        validate_selection(names, &available)?;
        Ok(available
            .into_iter()
            .filter(|s| names.is_empty() && !s.fixture || names.contains(&s.name))
            .collect())
    }

    pub fn compose_command(&self, service: &LocalService) -> Result<Vec<String>> {
        let env = compose_environment(&self.runtime())?;
        ensure!(
            env == "development",
            "The local launcher preserves development volumes; use generic Compose elsewhere"
        );
        let project = format!("{PROJECT_PREFIX}-{env}-{}", service.name);
        let mut parts = args(&["docker", "compose", "--project-name", &project]);
        append_path_argument(&mut parts, "--env-file", &self.runtime());
        let identity = self.state.join("identity.env");
        if identity.is_file() {
            append_path_argument(&mut parts, "--env-file", &identity);
        }
        append_path_argument(&mut parts, "--file", &service.compose);
        let local = service.compose.with_file_name("docker-compose.local.yaml");
        if !service.fixture && local.is_file() {
            append_path_argument(&mut parts, "--file", &local);
        }
        Ok(parts)
    }
    pub fn compose_action(&self, service: &LocalService, argv: &[&str]) -> Result<()> {
        ensure!(!argv.is_empty(), "Missing Docker Compose action");
        if argv[0] != "stop" {
            self.validate_runtime_paths()?;
        }
        let mut command = self.compose_command(service)?;
        command.extend(argv.iter().map(|s| (*s).to_string()));
        if service.name == "gateway" && argv[0] != "stop" {
            self.run_gateway_command(&command)
        } else {
            self.runner.run(&command, &[])
        }
    }

    fn validate_runtime_paths(&self) -> Result<()> {
        for path in [self.runtime(), self.state.join("identity.env")] {
            if path.is_file() {
                validate_inputs(&path)?;
            }
        }
        Ok(())
    }

    fn run_gateway_command(&self, command: &[String]) -> Result<()> {
        let pat = self.state.join("zitadel-bootstrap/admin.pat");
        ensure!(
            pat.is_file(),
            "Start isolated identity fixture before Gateway"
        );
        let token = fs::read_to_string(pat)?;
        self.runner
            .run(command, &[("OIDC_PROVISIONING_TOKEN", token.trim())])
    }
    fn check_docker_active(&self, filters: &[String]) -> Result<bool> {
        let mut cmd = args(&["docker", "ps"]);
        for filter in filters {
            cmd.push("--filter".into());
            cmd.push(filter.clone());
        }
        cmd.push("--quiet".into());
        Ok(!self.runner.output(&cmd)?.trim().is_empty())
    }
    pub fn require_legacy_stack_stopped(&self) -> Result<()> {
        let previous = self
            .config
            .get("previous_projects")
            .cloned()
            .unwrap_or_else(|| json!(["briareus-v1-local"]));
        let projects = previous
            .as_array()
            .context("Invalid previous local project identities")?;
        for entry in projects {
            let project = entry
                .as_str()
                .context("Invalid previous local project identities")?;
            if self.check_docker_active(&[format!("label=com.docker.compose.project={project}")])? {
                bail!("Stop the old {project} stack before starting replacement owners");
            }
        }
        Ok(())
    }
    pub fn require_replaced_writers_stopped(&self, names: &[String]) -> Result<()> {
        let projects = config_mapping(
            &self.config,
            "replaced_projects",
            "Invalid local replacement projects",
        )?;
        let services = config_mapping(
            &self.config,
            "replaced_services",
            "Invalid local replacement services",
        )?;
        for name in names {
            let previous = projects.get(name).cloned().unwrap_or_else(|| json!([]));
            self.require_previous_projects_stopped(name, &previous)?;
            let previous = services.get(name).cloned().unwrap_or_else(|| json!([]));
            self.require_previous_services_stopped(name, &previous)?;
        }
        Ok(())
    }

    fn require_previous_projects_stopped(&self, name: &str, previous: &Value) -> Result<()> {
        for item in previous
            .as_array()
            .context("Invalid local replacement project identities")?
        {
            let project = item
                .as_str()
                .context("Invalid local replacement project identities")?;
            if self.check_docker_active(&[format!("label=com.docker.compose.project={project}")])? {
                bail!("Stop {project} before starting replacement {name} owner");
            }
        }
        Ok(())
    }

    fn require_previous_services_stopped(&self, name: &str, previous: &Value) -> Result<()> {
        for item in previous
            .as_array()
            .context("Invalid previous service identities")?
        {
            let project = previous_identity(&item["project"])?;
            let service = previous_identity(&item["service"])?;
            if self.check_docker_active(&[
                format!("label=com.docker.compose.project={project}"),
                format!("label=com.docker.compose.service={service}"),
            ])? {
                bail!(
                    "Stop the previous {service} container before starting its replacement in {name}"
                );
            }
        }
        Ok(())
    }

    fn networks(&self) -> Result<()> {
        let env = compose_environment(&self.runtime())?;
        let name = format!("{PROJECT_PREFIX}-{env}-private");
        if !self
            .runner
            .success(&args(&["docker", "network", "inspect", &name]))?
        {
            self.create_network(&name, &env)?;
        }
        Ok(())
    }

    fn create_network(&self, name: &str, env: &str) -> Result<()> {
        self.runner.run(
            &args(&[
                "docker",
                "network",
                "create",
                "--label",
                "briareus.version=1",
                "--label",
                &format!("deployment.environment={env}"),
                name,
            ]),
            &[],
        )
    }

    pub fn bootstrap_identity(&self) -> Result<()> {
        let identity = self.state.join("identity.env");
        let issuer = if identity.is_file() {
            validate_inputs(&identity)?
                .get("OIDC_ISSUER_URL")
                .cloned()
                .context("Existing identity configuration requires OIDC_ISSUER_URL")?
        } else {
            "http://auth.briareus.localhost:18081".into()
        };
        identity::bootstrap(&self.state, &issuer, "http://localhost:18080")
    }
    pub fn start_dependencies(&self) -> Result<()> {
        self.init()?;
        self.require_legacy_stack_stopped()?;
        self.require_replaced_writers_stopped(&["dependencies".to_string()])?;
        self.networks()?;
        for service in self.selected(&["dependencies".into()])? {
            self.compose_action(&service, &["up", "-d", "--wait", "--wait-timeout", "300"])?;
        }
        Ok(())
    }
    pub fn start_identity_fixture(&self) -> Result<()> {
        self.init()?;
        self.require_legacy_stack_stopped()?;
        for service in self.selected(&["identity-test".into()])? {
            self.compose_action(&service, &["up", "-d", "--wait", "--wait-timeout", "300"])?;
        }
        Ok(())
    }
    pub fn build(&self, names: &[String]) -> Result<()> {
        self.init()?;
        for service in self.selected(names)? {
            if !service.fixture {
                self.compose_action(&service, &["build"])?;
            }
        }
        Ok(())
    }
    pub fn start(&self, names: &[String]) -> Result<()> {
        self.require_legacy_stack_stopped()?;
        let mut services = self.selected(names)?;
        self.require_replaced_writers_stopped(
            &services.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
        )?;
        self.networks()?;
        services.sort_by_key(|s| match s.name.as_str() {
            "dependencies" => 0,
            "gateway" => 1,
            "control-panel-api" => 2,
            _ => 3,
        });
        for service in services {
            self.start_service(&service)?;
        }
        Ok(())
    }

    fn start_service(&self, service: &LocalService) -> Result<()> {
        if service.name == "server" {
            self.prepare_local_server_home(service)?;
        }
        let timeout = if service.name == "dependencies" || service.fixture {
            "300"
        } else {
            "180"
        };
        self.compose_action(service, &["up", "-d", "--wait", "--wait-timeout", timeout])
    }

    pub fn stop(&self, names: &[String]) -> Result<()> {
        for service in self.selected(names)? {
            self.compose_action(&service, &["stop"])?;
        }
        Ok(())
    }
    pub fn validate(&self, names: &[String]) -> Result<()> {
        for service in self.selected(names)? {
            self.compose_action(&service, &["config", "--quiet"])?;
        }
        Ok(())
    }
    pub fn status(&self) -> Result<()> {
        let env = compose_environment(&self.runtime())?;
        for service in self.available()? {
            self.status_for(&format!("{PROJECT_PREFIX}-{env}-{}", service.name))?;
        }
        println!(
            "Dependencies are one deployment with three containers. ZITADEL is external; identity-test is an optional isolated test fixture outside the Briareus network."
        );
        Ok(())
    }

    fn status_for(&self, name: &str) -> Result<()> {
        self.runner.run(
            &args(&[
                "docker",
                "ps",
                "-a",
                "--filter",
                &format!("label=com.docker.compose.project={name}"),
                "--format",
                "{{.Names}}\t{{.Status}}",
            ]),
            &[],
        )
    }
}
fn previous_identity(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|x| !x.is_empty())
        .context("Invalid previous service identity")
}

fn append_path_argument(parts: &mut Vec<String>, option: &str, path: &Path) {
    parts.push(option.into());
    parts.push(path.display().to_string());
}

fn validate_selection(names: &[String], available: &[LocalService]) -> Result<()> {
    let known: BTreeSet<_> = available.iter().map(|x| x.name.as_str()).collect();
    let missing: BTreeSet<_> = names
        .iter()
        .filter(|s| !known.contains(s.as_str()))
        .collect();
    ensure!(
        missing.is_empty(),
        "Unknown services: {}",
        missing
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}
