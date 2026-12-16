use briareus_control_panel_api::runtime::Runtime;

async fn stop_workers(workers: Vec<tokio::task::JoinHandle<()>>) {
    for worker in &workers {
        worker.abort();
    }
    for worker in workers {
        let _ = worker.await;
    }
}

async fn serve_until_shutdown(
    listener: tokio::net::TcpListener,
    runtime: Runtime,
) -> anyhow::Result<()> {
    let app = runtime.router();
    let workers = runtime.spawn_background_tasks();
    eprintln!("Control Panel API ready");
    let mut server = tokio::spawn(async move { axum::serve(listener, app).await });
    let outcome: anyhow::Result<()> = tokio::select! {
        result = &mut server => {
            result??;
            Ok(())
        },
        _ = shutdown() => {
            server.abort();
            let _ = server.await;
            Ok(())
        },
    };
    stop_workers(workers).await;
    runtime.shutdown().await;
    outcome
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "8000".into())
        .parse::<u16>()?;
    let host = std::env::var("BIND_HOST").unwrap_or_else(|_| "0.0.0.0".into());
    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
    serve_until_shutdown(listener, Runtime::from_env().await?).await
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
