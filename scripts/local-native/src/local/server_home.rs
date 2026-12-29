//! Validate the server workspace and legacy home volume before startup.
use super::*;
use regex::Regex;

impl<R: Runner> Local<R> {
    fn home_volume_names(&self) -> Result<(String, String)> {
        let values = runtime_values(&self.runtime())?;
        let workspace = std::env::var("BRIAREUS_LOCAL_WORKSPACE_VOLUME")
            .ok()
            .or_else(|| values.get("BRIAREUS_LOCAL_WORKSPACE_VOLUME").cloned())
            .unwrap_or_else(|| "briareus-v1-local-workspace".into());
        let legacy = std::env::var("BRIAREUS_LOCAL_TERMINAL_HOME_VOLUME")
            .ok()
            .or_else(|| values.get("BRIAREUS_LOCAL_TERMINAL_HOME_VOLUME").cloned())
            .unwrap_or_else(|| "briareus-v1-local-terminal-home".into());
        let valid = Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$")?;
        ensure!(
            valid.is_match(&workspace) && valid.is_match(&legacy),
            "Invalid local workspace or legacy home volume name"
        );
        Ok((workspace, legacy))
    }

    pub fn prepare_local_server_home(&self, service: &LocalService) -> Result<()> {
        let (workspace, legacy) = self.home_volume_names()?;
        let volumes =
            self.runner
                .output(&args(&["docker", "volume", "ls", "--format", "{{.Name}}"]))?;
        let names = volumes.lines().collect::<BTreeSet<_>>();
        ensure!(
            names.contains(workspace.as_str()),
            "Start local Dependencies to create the workspace volume first"
        );
        self.ensure_local_server_image(service)?;
        let mode = if names.contains(legacy.as_str()) {
            "legacy"
        } else {
            "fresh"
        };
        self.runner.run(&home_preflight_args(&workspace, mode), &[])
    }

    fn ensure_local_server_image(&self, service: &LocalService) -> Result<()> {
        if !self
            .runner
            .success(&args(&["docker", "image", "inspect", LOCAL_SERVER_IMAGE]))?
        {
            self.compose_action(service, &["build"])?;
        }
        Ok(())
    }
}

const LOCAL_SERVER_IMAGE: &str = "briareus-v1-server:local";

fn home_preflight_args(workspace: &str, mode: &str) -> Vec<String> {
    args(&[
        "docker",
        "run",
        "--rm",
        "--network",
        "none",
        "--user",
        "0:0",
        "--mount",
        &format!("type=volume,source={workspace},target=/workspace,volume-nocopy"),
        "--entrypoint",
        "/bin/sh",
        LOCAL_SERVER_IMAGE,
        "-ec",
        HOME_PREFLIGHT,
        "home-preflight",
        mode,
    ])
}
// This command is the same in-container filesystem preflight previously run by the
// Python launcher. It executes only in an explicitly requested local Server start.
pub(super) const HOME_PREFLIGHT: &str = r#"
set -eu
if [ -e /workspace/home ] || [ -L /workspace/home ]; then
    echo 'Migrate the existing home/agent subpath to .state/server before starting Server' >&2
    exit 1
fi
if [ ! -e /workspace/.state/server ] && [ ! -L /workspace/.state/server ]; then
    if [ "$1" = legacy ]; then
        echo 'Migrate the existing terminal-home volume before starting Server' >&2
        exit 1
    fi
    chown 0:0 /workspace
    chmod 1777 /workspace
    [ ! -L /workspace/.state ]
    if [ ! -e /workspace/.state ]; then
        install -d -o 0 -g 0 -m 0700 /workspace/.state
    fi
    [ "$(stat -c '%u:%g:%a' /workspace/.state)" = 0:0:700 ]
    install -d -o 1000 -g 1000 -m 0700 /workspace/.state/server
fi
[ ! -L /workspace/.state ] && [ ! -L /workspace/.state/server ]
[ -d /workspace/.state ] && [ -d /workspace/.state/server ]
[ "$(stat -c '%u:%a' /workspace)" = 0:1777 ]
[ "$(stat -c '%u:%g:%a' /workspace/.state)" = 0:0:700 ]
[ "$(stat -c '%u:%g:%a' /workspace/.state/server)" = 1000:1000:700 ]
if [ "$1" = legacy ] &&
    [ -z "$(find /workspace/.state/server -mindepth 1 -maxdepth 1 -print -quit)" ]; then
    echo 'Existing terminal-home volume requires migration, not an empty home' >&2
    exit 1
fi
[ ! -L /workspace/caches ]
if [ ! -d /workspace/caches ]; then
    install -d -o 0 -g 0 -m 0755 /workspace/caches
fi
[ "$(stat -c '%u:%g:%a' /workspace/caches)" = 0:0:755 ]
[ ! -L /workspace/caches/server ] && [ ! -L /workspace/caches/server/data ]
if [ ! -e /workspace/caches/server ]; then
    install -d -o 0 -g 0 -m 0700 /workspace/caches/server
    install -d -o 1000 -g 1000 -m 0700 /workspace/caches/server/data
fi
[ -d /workspace/caches/server ] && [ -d /workspace/caches/server/data ]
case "$(stat -c '%u:%g:%a' /workspace/caches/server)" in
    0:0:700|0:41001:710) ;;
    *) echo 'Unexpected Server cache parent ownership' >&2; exit 1 ;;
esac
[ "$(stat -c '%u:%g:%a' /workspace/caches/server/data)" = 1000:1000:700 ]
"#;
