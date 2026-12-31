mod config;
mod mcp;
mod projects;
mod provider;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--check-provider") {
        provider::health(&config::Settings::from_env()?).await?;
        return Ok(());
    }
    mcp::run().await
}
