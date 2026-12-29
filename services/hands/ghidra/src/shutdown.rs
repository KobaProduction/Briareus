//! Bound the HTTP drain independently of the remaining session teardown.
use super::{Jobs, stop_admission, wait_for_signal};
use std::{future::IntoFuture, io, time::Duration};
use tokio::{
    net::TcpListener,
    sync::oneshot,
    time::{Instant, timeout_at},
};

const TOTAL: Duration = Duration::from_secs(165);
const HTTP_GRACE: Duration = Duration::from_secs(15);

pub(super) async fn serve(
    listener: TcpListener,
    app: axum::Router,
    jobs: Option<Jobs>,
) -> (io::Result<()>, Instant) {
    serve_until(listener, app, jobs, wait_for_signal(), HTTP_GRACE).await
}

async fn serve_until(
    listener: TcpListener,
    app: axum::Router,
    jobs: Option<Jobs>,
    signal: impl Future<Output = ()>,
    grace: Duration,
) -> (io::Result<()>, Instant) {
    let (stop, rx) = oneshot::channel::<()>();
    let http = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = rx.await;
        })
        .into_future();
    tokio::pin!(http);
    tokio::select! {
        result=&mut http=>return (result,Instant::now()+TOTAL),
        _=signal=>{}
    }
    let started = Instant::now();
    let _ = stop.send(());
    stop_admission(jobs);
    let result = timeout_at(started + grace, http)
        .await
        .unwrap_or_else(timed_out);
    (result, started + TOTAL)
}

fn timed_out(_: tokio::time::error::Elapsed) -> io::Result<()> {
    eprintln!("Ghidra HTTP drain timed out. Busy sessions remain protected.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::Notify;

    fn hanging_app(started: Arc<Notify>) -> axum::Router {
        let handler = move || async move {
            started.notify_one();
            std::future::pending::<()>().await
        };
        axum::Router::new().route("/", axum::routing::get(handler))
    }

    #[tokio::test]
    async fn hanging_request_cannot_consume_session_shutdown_budget() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let started = Arc::new(Notify::new());
        let app = hanging_app(started.clone());
        let grace = Duration::from_millis(60);
        let serve = serve_until(listener, app, None, started.notified(), grace);
        let client = tokio::spawn(reqwest::get(url));
        let before = Instant::now();
        let (result, deadline) = timeout_at(before + Duration::from_secs(3), serve)
            .await
            .unwrap();
        result.unwrap();
        client.abort();
        assert!(deadline >= before + TOTAL);
        assert!(deadline <= Instant::now() + TOTAL - Duration::from_millis(50));
        assert!(deadline > Instant::now() + Duration::from_secs(65));
    }
}
