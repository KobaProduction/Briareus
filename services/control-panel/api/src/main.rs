use briareus_control_panel_api::runtime::Runtime;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "8000".into())
        .parse::<u16>()?;
    let host = std::env::var("BIND_HOST").unwrap_or_else(|_| "0.0.0.0".into());
    let listen = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
    let runtime = Runtime::from_env().await?;
    let app = runtime.router();
    let workers = runtime.spawn_background_tasks();
    eprintln!("Control Panel API ready");
    let mut server = tokio::spawn(async move { axum::serve(listen, app).await });
    tokio::select! {
        result=&mut server=>{result??;},
        _=shutdown()=>{
            server.abort();
            let _=server.await;
        }
    }
    for task in &workers {
        task.abort();
    }
    for task in workers {
        let _ = task.await;
    }
    runtime.shutdown().await;
    Ok(())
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
