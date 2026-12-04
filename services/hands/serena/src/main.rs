mod config;
mod engine;
mod mcp;
mod projects;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    mcp::run().await
}
