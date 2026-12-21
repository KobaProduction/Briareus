//! Analyzer-G composition root; Gateway remains the public authorization owner.
mod analysis_job;
mod annotations;
mod backend;
mod catalog;
mod confidence;
mod config;
mod families;
mod guidance;
mod hashes;
mod mcp;
mod operations;
mod query;
mod references;
mod runtime;
mod scripts;
mod settings;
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
