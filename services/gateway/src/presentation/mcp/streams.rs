use super::*;

use std::pin::Pin;

type ByteStream<E> = Pin<Box<dyn futures_util::Stream<Item = Result<axum::body::Bytes, E>> + Send>>;
struct RequestStreamState {
    input: ByteStream<axum::Error>,
    observer: RequestObserver,
    journal: AuditJournal,
    id: u64,
}

struct RelayStreamState {
    input: ByteStream<reqwest::Error>,
    boundary: Arc<SessionBoundary>,
    _permit: tokio::sync::OwnedSemaphorePermit,
    audit: Option<AuditTap>,
    ticket: Option<AuditTicket>,
}

fn observe_request_chunk(
    observer: &RequestObserver,
    item: &Result<axum::body::Bytes, axum::Error>,
) {
    if let (Some(probe), Ok(bytes)) = (observer, item)
        && let Ok(mut probe) = probe.lock()
    {
        probe.request_chunk(bytes);
    }
}

async fn identify_request_tool(
    observer: &RequestObserver,
    journal: &AuditJournal,
    id: u64,
) -> Result<(), std::io::Error> {
    let tool = observer.as_ref().and_then(|shared| {
        let mut probe = shared.lock().ok()?;
        probe.request_complete();
        probe.tool_name()
    });
    if let Some(tool) = tool {
        journal
            .identify(id, tool)
            .await
            .map_err(|_| std::io::Error::other("Gateway audit tool identification failed"))?;
    }
    Ok(())
}

async fn request_stream_step(
    mut state: RequestStreamState,
) -> Option<(Result<axum::body::Bytes, axum::Error>, RequestStreamState)> {
    match state.input.next().await {
        Some(item) => {
            observe_request_chunk(&state.observer, &item);
            Some((item, state))
        }
        None => match identify_request_tool(&state.observer, &state.journal, state.id).await {
            Ok(()) => None,
            Err(error) => {
                state.observer = None;
                Some((Err(axum::Error::new(error)), state))
            }
        },
    }
}

pub(super) fn inspected_request_stream(
    body: Body,
    observer: RequestObserver,
    journal: AuditJournal,
    id: u64,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Send {
    let state = RequestStreamState {
        input: Box::pin(body.into_data_stream()),
        observer,
        journal,
        id,
    };
    futures_util::stream::unfold(state, request_stream_step)
}

async fn relay_inspection(
    chunk: &Option<Result<axum::body::Bytes, reqwest::Error>>,
    audit: &mut Option<AuditTap>,
    boundary: &SessionBoundary,
    deadline: Instant,
) -> bool {
    let Some(tap) = audit.as_mut() else {
        return true;
    };
    match chunk {
        Some(item) => tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => false,
            _ = boundary.invalidated() => false,
            _ = tap.observe(item) => true,
        },
        None => {
            tap.completed();
            true
        }
    }
}

async fn finish_relay_audit(
    ticket: Option<AuditTicket>,
    audit: &mut Option<AuditTap>,
    status: StatusCode,
) {
    let Some(ticket) = ticket else { return };
    let observation = match audit.as_mut() {
        Some(tap) => tap.snapshot().await,
        None => None,
    };
    if ticket.complete(status.as_u16(), observation).await.is_err() {
        eprintln!(
            "Gateway durable MCP audit completion failed; subsequent writes may be unavailable"
        );
    }
}

async fn relay_stream_step(
    mut state: RelayStreamState,
    deadline: Instant,
    status: StatusCode,
) -> Option<(Result<axum::body::Bytes, reqwest::Error>, RelayStreamState)> {
    let chunk = tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => return None,
        _ = state.boundary.invalidated() => return None,
        chunk = state.input.next() => chunk,
    };
    if !relay_inspection(&chunk, &mut state.audit, &state.boundary, deadline).await {
        return None;
    }
    if chunk.is_none() {
        finish_relay_audit(state.ticket.take(), &mut state.audit, status).await;
    }
    chunk.map(|value| (value, state))
}

pub(super) fn observed_response_stream(
    upstream: reqwest::Response,
    relay: RelayState,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, reqwest::Error>> + Send {
    let RelayState {
        boundary,
        permit,
        audit,
        ticket,
        deadline,
        status,
    } = relay;
    let state = RelayStreamState {
        input: Box::pin(upstream.bytes_stream()),
        boundary,
        _permit: permit,
        audit,
        ticket: Some(ticket),
    };
    futures_util::stream::unfold(state, move |state| async move {
        relay_stream_step(state, deadline, status).await
    })
}
