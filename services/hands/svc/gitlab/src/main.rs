use briareus_git::runtime::{Mode, run};
use briareus_gitlab::provider::GitLab;

fn configured_provider() -> GitLab {
    GitLab::default()
        .with_workspace_root(
            std::env::var("SERVER_MOUNT_PATH")
                .unwrap_or_else(|_| "/workspace".into())
                .into(),
        )
        .with_protected_branches(
            briareus_git::runtime::csv("GITLAB_PROTECTED_BRANCHES", "")
                .into_iter()
                .map(|branch| branch.to_lowercase())
                .collect(),
        )
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mode = Mode::from_args()?;
    let provider = configured_provider();
    let provider = if mode == Mode::Private {
        provider.with_server_push(briareus_git::local_git::ServerPush::private()?)
    } else {
        provider
    };
    run(provider, mode).await
}
