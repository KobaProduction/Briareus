//! Briareus Gateway process entrypoint.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    briareus_gateway::run().await
}
