//! Explicit local-only backend with test identity; never built into production.
#![forbid(unsafe_code)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    briareus_control_panel_api::local_ui_dev::run().await
}
