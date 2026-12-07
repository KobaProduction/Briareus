mod config;
mod engine;
mod mcp;
mod projects;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--check-engine") {
        engine::health(&config::Settings::from_env()?).await?;
        return Ok(());
    }
    mcp::run().await
}
