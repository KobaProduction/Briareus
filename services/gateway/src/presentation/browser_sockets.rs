//! Browser WebSocket ownership: public OIDC, exact Origin, private API relay.
//! This is not a public WebSocket proxy to arbitrary upstream hosts.
use std::{
    future::Future,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::{
        Path, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{self, client::IntoClientRequest, protocol::WebSocketConfig},
};

use super::http::AppState;
use crate::application::browser_session::{SessionLease, TICKET_PREFIX};
use std::sync::Arc;

fn protocol_token(headers: &HeaderMap) -> Option<String> {
    let mut has_protocol = false;
    let mut tokens = Vec::new();
    for header in headers.get_all(header::SEC_WEBSOCKET_PROTOCOL) {
        let value = header.to_str().ok()?;
        for part in value.split(',').map(str::trim) {
            if part == "briareus.v1" {
                has_protocol = true;
            }
            if let Some(value) = part.strip_prefix("bearer.") {
                tokens.push(value);
            }
        }
    }
    if has_protocol && tokens.len() == 1 && !tokens[0].is_empty() && tokens[0].len() <= 16384 {
        Some(tokens[0].to_owned())
    } else {
        None
    }
}

fn close(code: u16) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: "".into(),
    }))
}

struct RelayConfig {
    backend_url: String,
    bearer: String,
    origin: String,
    forwarded_host: String,
    forwarded_proto: String,
    expires_at: u64,
    lease: Option<SessionLease>,
    max_bytes: usize,
}

fn expiry_code(lease: Option<&SessionLease>, expires_at: u64) -> Option<u16> {
    if lease.is_some_and(|lease| !lease.session_active()) {
        return Some(4401);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |d| d.as_secs());
    (expires_at <= now).then_some(if lease.is_some() { 1012 } else { 4401 })
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(250);
const AUTHORITY_CHECK_INTERVAL: Duration = Duration::from_millis(100);

struct RelayAuthority {
    lease: Option<SessionLease>,
    expires_at: u64,
}

impl RelayAuthority {
    fn expiry(&self) -> Option<u16> {
        expiry_code(self.lease.as_ref(), self.expires_at)
    }

    async fn wait_inactive(&self) -> u16 {
        loop {
            if let Some(code) = self.expiry() {
                return code;
            }
            tokio::time::sleep(AUTHORITY_CHECK_INTERVAL).await;
        }
    }

    async fn guard<T>(
        &self,
        operation: impl Future<Output = T>,
        deadline: Duration,
    ) -> Result<T, RelayInterrupted> {
        let mut operation = std::pin::pin!(operation);
        // Recheck on every wakeup, including a writable sink waking before
        // the periodic revocation check. Do not start a write after expiry.
        let guarded = std::future::poll_fn(|cx| {
            if let Some(code) = self.expiry() {
                std::task::Poll::Ready(Err(RelayInterrupted::AuthorityEnded(code)))
            } else {
                operation.as_mut().poll(cx).map(Ok)
            }
        });
        bounded_io(guarded, self.wait_inactive(), deadline).await?
    }
}

#[derive(Debug, Eq, PartialEq)]
enum RelayInterrupted {
    AuthorityEnded(u16),
    Timeout,
}

/// A stalled connect/write must not suppress the authority check. Cancellation
/// of a partially written frame requires dropping the transport, not retrying
/// the write or flushing the outstanding frame after revocation.
async fn bounded_io<T>(
    operation: impl Future<Output = T>,
    inactive: impl Future<Output = u16>,
    deadline: Duration,
) -> Result<T, RelayInterrupted> {
    tokio::select! {
        biased;
        code = inactive => Err(RelayInterrupted::AuthorityEnded(code)),
        result = tokio::time::timeout(deadline, operation) =>
            result.map_err(|_| RelayInterrupted::Timeout),
    }
}

async fn relay(mut caller: WebSocket, configuration: RelayConfig) {
    let RelayConfig {
        backend_url,
        bearer,
        origin,
        forwarded_host,
        forwarded_proto,
        expires_at,
        lease,
        max_bytes,
    } = configuration;
    let authority = RelayAuthority { lease, expires_at };
    if let Some(code) = authority.expiry() {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, caller.send(close(code))).await;
        return;
    }
    let mut request = match backend_url.into_client_request() {
        Ok(request) => request,
        Err(_) => {
            let _ =
                tokio::time::timeout(CLOSE_TIMEOUT, caller.send(close(close_code::ERROR))).await;
            return;
        }
    };
    let headers = request.headers_mut();
    let values = [
        (header::AUTHORIZATION, format!("Bearer {bearer}")),
        (header::ORIGIN, origin),
        (header::SEC_WEBSOCKET_PROTOCOL, "briareus.v1".into()),
        (
            header::HeaderName::from_static("x-forwarded-host"),
            forwarded_host,
        ),
        (
            header::HeaderName::from_static("x-forwarded-proto"),
            forwarded_proto,
        ),
    ];
    for (name, value) in values {
        let Ok(value) = HeaderValue::from_str(&value) else {
            let _ =
                tokio::time::timeout(CLOSE_TIMEOUT, caller.send(close(close_code::ERROR))).await;
            return;
        };
        headers.insert(name, value);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(max_bytes))
        .max_frame_size(Some(max_bytes));
    let attempt = authority
        .guard(
            connect_async_with_config(request, Some(config), false),
            CONNECT_TIMEOUT,
        )
        .await;
    let backend = match attempt {
        Ok(Ok((backend, _))) => backend,
        failure => {
            let code = match failure {
                Err(RelayInterrupted::AuthorityEnded(code)) => code,
                _ => close_code::ERROR,
            };
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, caller.send(close(code))).await;
            return;
        }
    };
    let (mut backend_tx, mut backend_rx) = backend.split();
    let (mut caller_tx, mut caller_rx) = caller.split();
    loop {
        tokio::select! {
            code = authority.wait_inactive() => {
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, caller_tx.send(close(code))).await;
                return;
            }
            client_message = caller_rx.next() => {
                let Some(Ok(message)) = client_message else { break; };
                let translated = match message {
                    Message::Text(value) => tungstenite::Message::Text(value.to_string().into()),
                    Message::Binary(value) => tungstenite::Message::Binary(value),
                    Message::Ping(value) => tungstenite::Message::Ping(value),
                    Message::Pong(value) => tungstenite::Message::Pong(value),
                    Message::Close(_) => break,
                };
                if !matches!(
                    authority.guard(backend_tx.send(translated), WRITE_TIMEOUT).await,
                    Ok(Ok(()))
                ) {
                    // A canceled send may leave buffered data. Drop both
                    // transports; never flush it through a close handshake.
                    return;
                }
            }
            server_message = backend_rx.next() => {
                let Some(Ok(message)) = server_message else { break; };
                let translated = match message {
                    tungstenite::Message::Text(value) => Message::Text(value.to_string().into()),
                    tungstenite::Message::Binary(value) => Message::Binary(value),
                    tungstenite::Message::Ping(value) => Message::Ping(value),
                    tungstenite::Message::Pong(value) => Message::Pong(value),
                    tungstenite::Message::Close(frame) => {
                        if let Some(frame) = frame {
                            let code = u16::from(frame.code);
                            let code = if code == 4401 && authority.lease.as_ref().is_some_and(SessionLease::session_active) { 1012 } else { code };
                            let _ = tokio::time::timeout(CLOSE_TIMEOUT, caller_tx.send(close(code))).await;
                        }
                        return;
                    },
                    tungstenite::Message::Frame(_) => continue,
                };
                if !matches!(
                    authority.guard(caller_tx.send(translated), WRITE_TIMEOUT).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
        }
    }
    // Normal close is also bounded. An interrupted frame write never reaches
    // this branch; an expiry/revocation needs no unbounded close handshake.
    let _ = tokio::join!(
        tokio::time::timeout(CLOSE_TIMEOUT, backend_tx.close()),
        tokio::time::timeout(CLOSE_TIMEOUT, caller_tx.close()),
    );
}

fn panel_ws_url(state: &AppState, path: &str) -> Option<url::Url> {
    state.api.as_ref()?.internal_ws_url(path).ok()
}

fn validated_websocket_origin(state: &AppState, headers: &HeaderMap) -> Result<String, StatusCode> {
    let public_origin = state.auth.public_origin().ok_or(StatusCode::UNAUTHORIZED)?;
    let origins: Vec<_> = headers.get_all(header::ORIGIN).iter().collect();
    if origins.len() != 1 || origins[0].to_str().ok() != Some(public_origin) {
        return Err(StatusCode::FORBIDDEN);
    }
    let hosts: Vec<_> = headers.get_all(header::HOST).iter().collect();
    if hosts.len() != 1 || hosts[0].to_str().ok() != state.auth.public_host() {
        return Err(StatusCode::MISDIRECTED_REQUEST);
    }
    Ok(public_origin.to_owned())
}

async fn route(
    state: Arc<AppState>,
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
    target: &str,
) -> Response {
    let origin = match validated_websocket_origin(&state, &headers) {
        Ok(origin) => origin,
        Err(status) => return status.into_response(),
    };
    let session = if let Some(sessions) = state.sessions.as_ref() {
        match sessions.authorize(&headers, false).await {
            Ok(session) => session,
            Err(status) => return status.into_response(),
        }
    } else {
        None
    };
    let (token, principal, lease) = if let Some(session) = session {
        let protocols: Vec<_> = headers
            .get_all(header::SEC_WEBSOCKET_PROTOCOL)
            .iter()
            .collect();
        let valid = protocols.len() == 1
            && protocols[0].to_str().ok().is_some_and(|value| {
                let parts: Vec<_> = value.split(',').map(str::trim).collect();
                parts.len() == 2
                    && parts[0] == "briareus.v1"
                    && parts[1]
                        .strip_prefix("session.")
                        .is_some_and(|csrf| session.matches_csrf(csrf))
            });
        if !valid {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        (session.ticket, session.principal, Some(session.lease))
    } else {
        let Some(token) = protocol_token(&headers) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        if token.starts_with(TICKET_PREFIX) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let principal = match state.auth.verify_token(&token).await {
            Ok(principal) => principal,
            Err(error) => return state.auth.token_failure_status(&error).into_response(),
        };
        (token, principal, None)
    };
    let Some(url) = panel_ws_url(&state, target) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("https")
        .to_owned();
    let max_bytes = state.websocket_max_bytes;
    upgrade
        .protocols(["briareus.v1"])
        .max_message_size(max_bytes)
        .max_frame_size(max_bytes)
        .on_upgrade(move |caller| {
            relay(
                caller,
                RelayConfig {
                    backend_url: url.to_string(),
                    bearer: token,
                    origin,
                    forwarded_host: host,
                    forwarded_proto: proto,
                    expires_at: principal.expires_at,
                    lease,
                    max_bytes,
                },
            )
        })
}

pub async fn realtime(
    State(state): State<Arc<AppState>>,
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
) -> Response {
    route(state, upgrade, headers, "/admin/api/realtime").await
}

pub async fn operator(
    State(state): State<Arc<AppState>>,
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
) -> Response {
    route(state, upgrade, headers, "/admin/api/browser/operator/ws").await
}

pub async fn cdp(
    State(state): State<Arc<AppState>>,
    Path(target_id): Path<String>,
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
) -> Response {
    if target_id.is_empty()
        || target_id.len() > 128
        || !target_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let path = format!("/admin/api/browser/cdp/page/{target_id}");
    route(state, upgrade, headers, &path).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bearer_protocol_is_unambiguous() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("briareus.v1, bearer.fixture"),
        );
        assert_eq!(protocol_token(&headers).as_deref(), Some("fixture"));
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("briareus.v1, bearer.one, bearer.two"),
        );
        assert!(protocol_token(&headers).is_none());
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("bearer.fixture"),
        );
        assert!(protocol_token(&headers).is_none());
    }
    #[tokio::test]
    async fn blocked_write_is_interrupted_by_revocation_before_write_deadline() {
        let (revoke, revoked) = tokio::sync::oneshot::channel::<u16>();
        let mut write = std::pin::pin!(bounded_io(
            std::future::pending::<()>(),
            async { revoked.await.unwrap() },
            Duration::from_secs(5),
        ));
        assert!(futures_util::poll!(&mut write).is_pending());
        revoke.send(4401).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), write)
                .await
                .unwrap(),
            Err(RelayInterrupted::AuthorityEnded(4401))
        );
    }

    #[tokio::test]
    async fn blocked_write_is_bounded_even_when_authority_remains_valid() {
        assert_eq!(
            bounded_io(
                std::future::pending::<()>(),
                std::future::pending::<u16>(),
                Duration::from_millis(10),
            )
            .await,
            Err(RelayInterrupted::Timeout)
        );
    }

    #[tokio::test]
    async fn expired_authority_preempts_ready_write() {
        let authority = RelayAuthority {
            lease: None,
            expires_at: 0,
        };
        let written = std::sync::atomic::AtomicBool::new(false);
        let result = authority
            .guard(
                async {
                    written.store(true, std::sync::atomic::Ordering::Release);
                },
                WRITE_TIMEOUT,
            )
            .await;
        assert_eq!(result, Err(RelayInterrupted::AuthorityEnded(4401)));
        assert!(!written.load(std::sync::atomic::Ordering::Acquire));
    }
    #[tokio::test]
    async fn stalled_write_cannot_outlive_actual_token_expiry() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let authority = RelayAuthority {
            lease: None,
            expires_at: now + 1,
        };
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            authority.guard(std::future::pending::<()>(), WRITE_TIMEOUT),
        )
        .await
        .expect("authority must interrupt a stalled write");
        assert_eq!(result, Err(RelayInterrupted::AuthorityEnded(4401)));
    }
}
