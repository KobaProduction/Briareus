use briareus_git::runtime::{Mode, run};
use briareus_gitlab::provider::GitLab;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    run(
        GitLab::default()
            .with_workspace_root(
                std::env::var("SERVER_MOUNT_PATH")
                    .unwrap_or_else(|_| "/workspace".into())
                    .into(),
            )
            .with_protected_branches(
                briareus_git::runtime::csv("GITLAB_PROTECTED_BRANCHES", "")
                    .into_iter()
                    .map(|x| x.to_lowercase())
                    .collect(),
            ),
        Mode::from_args()?,
    )
    .await
}
