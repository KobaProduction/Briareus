#[tokio::main]
async fn main() -> anyhow::Result<()> {
    briareus_control_panel_api::run_chromium_controller().await
}
