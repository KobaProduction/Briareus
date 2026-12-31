mod accounts;
mod api;
mod mcp;
mod panel;
mod policy;
mod projection;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => mcp::run().await,
        [arg] if arg == "--provision-empty" => Ok(
            briareus_provider_accounts::ProviderAccountStore::provision_empty(
                briareus_provider_accounts::ProviderHand::Waylane,
                &accounts::WayLaneAccounts,
            )
            .await?,
        ),
        _ => anyhow::bail!("expected no arguments or --provision-empty"),
    }
}
