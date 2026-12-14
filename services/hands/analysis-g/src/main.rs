//! Analyzer-G composition root; Gateway remains the public authorization owner.
mod backend;
mod catalog;
mod config;
mod mcp;
mod runtime;
mod vocabulary;

use crate::{config::Config, runtime::AnalyzerRuntime};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    AnalyzerRuntime::start(Config::from_env()?)
        .await?
        .run()
        .await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = term.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
