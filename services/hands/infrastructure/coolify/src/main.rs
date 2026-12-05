mod api;
mod logs;
mod mcp;
mod operations;
mod variables;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    mcp::run().await
}
