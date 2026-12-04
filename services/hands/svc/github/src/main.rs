use briareus_git::runtime::{Mode, boolean, csv, run};
use briareus_github::provider::GitHub;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mode = Mode::from_args()?;
    let provider = GitHub::default()
        .with_workspace_root(
            std::env::var("SERVER_MOUNT_PATH")
                .unwrap_or_else(|_| "/workspace".into())
                .into(),
        )
        .with_read_settings(
            std::env::var("GITHUB_PUBLIC_READER_ACCOUNT")
                .unwrap_or_default()
                .trim()
                .into(),
            boolean("GITHUB_PUBLIC_ALLOW_ANONYMOUS_FALLBACK", true)?,
            csv("GITHUB_AGENT_PROTECTED_BRANCHES", "")
                .into_iter()
                .map(|x| x.to_lowercase())
                .collect(),
        )
        .with_review_settings(
            csv("GITHUB_AGENT_REQUIRED_CHECKS", "test,docker"),
            csv("GITHUB_AGENT_REQUIRED_REVIEWERS", ""),
        );
    let provider = match std::env::var("BRIAREUS_TEST_GITHUB_ORIGIN") {
        Ok(origin) if mode == Mode::Local => provider.with_fixture_origin(&origin)?,
        Ok(_) => return Err(briareus_hand_core::HandError::Configuration.into()),
        Err(std::env::VarError::NotPresent) => provider,
        Err(error) => return Err(error.into()),
    };
    let provider = if mode == Mode::Private {
        provider.with_server_push(briareus_git::local_git::ServerPush::private()?)
    } else {
        provider
    };
    run(provider, mode).await
}
