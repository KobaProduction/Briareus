mod accounts;
use briareus_git::runtime::{Mode, boolean, csv, run_with_adapter};
use briareus_github::provider::GitHub;

type StartupError = Box<dyn std::error::Error + Send + Sync>;

fn configured_read_settings(provider: GitHub) -> Result<GitHub, StartupError> {
    let reader = std::env::var("GITHUB_PUBLIC_READER_ACCOUNT")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let anonymous = boolean("GITHUB_PUBLIC_ALLOW_ANONYMOUS_FALLBACK", true)?;
    let protected = csv("GITHUB_AGENT_PROTECTED_BRANCHES", "")
        .into_iter()
        .map(|branch| branch.to_lowercase())
        .collect();
    Ok(provider.with_read_settings(reader, anonymous, protected))
}

fn configured_provider() -> Result<GitHub, StartupError> {
    let provider = GitHub::default().with_workspace_root(
        std::env::var("SERVER_MOUNT_PATH")
            .unwrap_or_else(|_| "/workspace".into())
            .into(),
    );
    let provider = configured_read_settings(provider)?;
    Ok(provider.with_review_settings(
        csv("GITHUB_AGENT_REQUIRED_CHECKS", "test,docker"),
        csv("GITHUB_AGENT_REQUIRED_REVIEWERS", ""),
    ))
}

fn fixture_origin(provider: GitHub, mode: Mode) -> Result<GitHub, StartupError> {
    match std::env::var("BRIAREUS_TEST_GITHUB_ORIGIN") {
        Ok(origin) if mode == Mode::Local => Ok(provider.with_fixture_origin(&origin)?),
        Ok(_) => Err(briareus_hand_core::HandError::Configuration.into()),
        Err(std::env::VarError::NotPresent) => Ok(provider),
        Err(error) => Err(error.into()),
    }
}

fn configured_push(provider: GitHub, mode: Mode) -> Result<GitHub, StartupError> {
    if mode == Mode::Private {
        Ok(provider.with_server_push(briareus_git::local_git::ServerPush::private()?))
    } else {
        Ok(provider)
    }
}

#[tokio::main]
async fn main() -> Result<(), StartupError> {
    let mode = Mode::from_args()?;
    let provider = configured_provider()?;
    let provider = fixture_origin(provider, mode)?;
    run_with_adapter(
        configured_push(provider, mode)?,
        mode,
        Some(&accounts::GitHubAccounts),
    )
    .await
}
