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
use crate::application::browser_session::{AuthorizedSession, SessionLease, TICKET_PREFIX};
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

struct RelayAuthority<'a> {
    lease: Option<&'a SessionLease>,
    expires_at: u64,
}

impl RelayAuthority<'_> {
    fn expiry(&self) -> Option<u16> {
        expiry_code(self.lease, self.expires_at)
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

type BackendWebSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug)]
enum BackendRequestError {
    InvalidUrl,
    InvalidHeader,
}

#[derive(Debug)]
enum BackendConnectError {
    AuthorityEnded(u16),
    Failed,
}

fn insert_backend_header(
    headers: &mut HeaderMap,
    name: header::HeaderName,
    value: &str,
) -> Result<(), BackendRequestError> {
    let value = HeaderValue::from_str(value).map_err(|_| BackendRequestError::InvalidHeader)?;
    headers.insert(name, value);
    Ok(())
}

fn set_backend_authority(
    headers: &mut HeaderMap,
    configuration: &RelayConfig,
) -> Result<(), BackendRequestError> {
    insert_backend_header(
        headers,
        header::AUTHORIZATION,
        &format!("Bearer {}", configuration.bearer),
    )?;
    insert_backend_header(headers, header::ORIGIN, &configuration.origin)?;
    insert_backend_header(headers, header::SEC_WEBSOCKET_PROTOCOL, "briareus.v1")
}

fn set_forwarded_headers(
    headers: &mut HeaderMap,
    configuration: &RelayConfig,
) -> Result<(), BackendRequestError> {
    insert_backend_header(
        headers,
        header::HeaderName::from_static("x-forwarded-host"),
        &configuration.forwarded_host,
    )?;
    insert_backend_header(
        headers,
        header::HeaderName::from_static("x-forwarded-proto"),
        &configuration.forwarded_proto,
    )
}

fn backend_request(
    configuration: &RelayConfig,
) -> Result<axum::http::Request<()>, BackendRequestError> {
    let mut request = configuration
        .backend_url
        .clone()
        .into_client_request()
        .map_err(|_| BackendRequestError::InvalidUrl)?;
    set_backend_authority(request.headers_mut(), configuration)?;
    set_forwarded_headers(request.headers_mut(), configuration)?;
    Ok(request)
}

async fn send_caller_close(caller: &mut WebSocket, code: u16) {
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, caller.send(close(code))).await;
}

async fn connect_backend(
    authority: &RelayAuthority<'_>,
    request: axum::http::Request<()>,
    max_bytes: usize,
) -> Result<BackendWebSocket, BackendConnectError> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(max_bytes))
        .max_frame_size(Some(max_bytes));
    let attempt = authority
        .guard(
            connect_async_with_config(request, Some(config), false),
            CONNECT_TIMEOUT,
        )
        .await;
    match attempt {
        Ok(Ok((backend, _))) => Ok(backend),
        Err(RelayInterrupted::AuthorityEnded(code)) => {
            Err(BackendConnectError::AuthorityEnded(code))
        }
        _ => Err(BackendConnectError::Failed),
    }
}

async fn close_if_expired(caller: &mut WebSocket, authority: &RelayAuthority<'_>) -> bool {
    let Some(code) = authority.expiry() else {
        return false;
    };
    send_caller_close(caller, code).await;
    true
}

async fn connect_or_close(
    caller: &mut WebSocket,
    authority: &RelayAuthority<'_>,
    configuration: &RelayConfig,
) -> Option<BackendWebSocket> {
    let request = match backend_request(configuration) {
        Ok(request) => request,
        Err(BackendRequestError::InvalidUrl | BackendRequestError::InvalidHeader) => {
            send_caller_close(caller, close_code::ERROR).await;
            return None;
        }
    };
    match connect_backend(authority, request, configuration.max_bytes).await {
        Ok(backend) => Some(backend),
        Err(BackendConnectError::AuthorityEnded(code)) => {
            send_caller_close(caller, code).await;
            None
        }
        Err(BackendConnectError::Failed) => {
            send_caller_close(caller, close_code::ERROR).await;
            None
        }
    }
}

async fn relay(mut caller: WebSocket, configuration: RelayConfig) {
    let authority = RelayAuthority {
        lease: configuration.lease.as_ref(),
        expires_at: configuration.expires_at,
    };
    if close_if_expired(&mut caller, &authority).await {
        return;
    }
    let Some(backend) = connect_or_close(&mut caller, &authority, &configuration).await else {
        return;
    };
    relay_connected(caller, backend, authority).await;
}

#[derive(Clone, Copy)]
enum RelayFlow {
    Continue,
    Close,
    Return,
}

fn translate_client_message(message: Message) -> Option<tungstenite::Message> {
    match message {
        Message::Text(value) => Some(tungstenite::Message::Text(value.to_string().into())),
        Message::Binary(value) => Some(tungstenite::Message::Binary(value)),
        Message::Ping(value) => Some(tungstenite::Message::Ping(value)),
        Message::Pong(value) => Some(tungstenite::Message::Pong(value)),
        Message::Close(_) => None,
    }
}

enum ServerMessage {
    Forward(Message),
    Close(Option<u16>),
    Ignore,
}

fn translate_server_message(message: tungstenite::Message) -> ServerMessage {
    match message {
        tungstenite::Message::Text(value) => {
            ServerMessage::Forward(Message::Text(value.to_string().into()))
        }
        tungstenite::Message::Binary(value) => ServerMessage::Forward(Message::Binary(value)),
        tungstenite::Message::Ping(value) => ServerMessage::Forward(Message::Ping(value)),
        tungstenite::Message::Pong(value) => ServerMessage::Forward(Message::Pong(value)),
        tungstenite::Message::Close(frame) => {
            ServerMessage::Close(frame.map(|frame| u16::from(frame.code)))
        }
        tungstenite::Message::Frame(_) => ServerMessage::Ignore,
    }
}

// A canceled send may leave a partial frame buffered. A failed guard must
// return from the relay and drop both transports without retrying or flushing.

async fn send_guarded<S, Item>(authority: &RelayAuthority<'_>, sink: &mut S, message: Item) -> bool
where
    S: futures_util::Sink<Item> + Unpin + Send,
    S::Error: Send,
    Item: Send,
{
    matches!(
        authority.guard(sink.send(message), WRITE_TIMEOUT).await,
        Ok(Ok(()))
    )
}

async fn relay_client_message(
    authority: &RelayAuthority<'_>,
    message: Option<Result<Message, axum::Error>>,
    backend: &mut futures_util::stream::SplitSink<BackendWebSocket, tungstenite::Message>,
) -> RelayFlow {
    let Some(Ok(message)) = message else {
        return RelayFlow::Close;
    };
    let Some(message) = translate_client_message(message) else {
        return RelayFlow::Close;
    };
    if send_guarded(authority, backend, message).await {
        RelayFlow::Continue
    } else {
        RelayFlow::Return
    }
}

async fn forward_backend_close(
    authority: &RelayAuthority<'_>,
    caller: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    code: Option<u16>,
) -> RelayFlow {
    let Some(code) = code else {
        return RelayFlow::Return;
    };
    let code = if code == 4401 && authority.lease.is_some_and(SessionLease::session_active) {
        1012
    } else {
        code
    };
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, caller.send(close(code))).await;
    RelayFlow::Return
}

async fn forward_server_message(
    authority: &RelayAuthority<'_>,
    caller: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    message: Message,
) -> RelayFlow {
    if send_guarded(authority, caller, message).await {
        RelayFlow::Continue
    } else {
        RelayFlow::Return
    }
}

async fn relay_server_message(
    authority: &RelayAuthority<'_>,
    message: Option<Result<tungstenite::Message, tungstenite::Error>>,
    caller: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) -> RelayFlow {
    let Some(Ok(message)) = message else {
        return RelayFlow::Close;
    };
    match translate_server_message(message) {
        ServerMessage::Close(code) => forward_backend_close(authority, caller, code).await,
        ServerMessage::Ignore => RelayFlow::Continue,
        ServerMessage::Forward(message) => forward_server_message(authority, caller, message).await,
    }
}

// Only normal stream termination reaches this handshake. Interrupted writes
// return earlier and drop both transports without flushing buffered frames.

async fn close_transports(
    backend: &mut futures_util::stream::SplitSink<BackendWebSocket, tungstenite::Message>,
    caller: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) {
    let _ = tokio::join!(
        tokio::time::timeout(CLOSE_TIMEOUT, backend.close()),
        tokio::time::timeout(CLOSE_TIMEOUT, caller.close()),
    );
}

async fn relay_messages(
    authority: &RelayAuthority<'_>,
    caller_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    caller_rx: &mut futures_util::stream::SplitStream<WebSocket>,
    backend_tx: &mut futures_util::stream::SplitSink<BackendWebSocket, tungstenite::Message>,
    backend_rx: &mut futures_util::stream::SplitStream<BackendWebSocket>,
) {
    loop {
        let flow = tokio::select! {
            code = authority.wait_inactive() => {
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, caller_tx.send(close(code))).await;
                RelayFlow::Return
            }
            message = caller_rx.next() => relay_client_message(authority, message, backend_tx).await,
            message = backend_rx.next() => relay_server_message(authority, message, caller_tx).await,
        };
        match flow {
            RelayFlow::Continue => {}
            RelayFlow::Close => break,
            RelayFlow::Return => return,
        }
    }
    close_transports(backend_tx, caller_tx).await;
}

async fn relay_connected(
    caller: WebSocket,
    backend: BackendWebSocket,
    authority: RelayAuthority<'_>,
) {
    let (mut backend_tx, mut backend_rx) = backend.split();
    let (mut caller_tx, mut caller_rx) = caller.split();
    relay_messages(
        &authority,
        &mut caller_tx,
        &mut caller_rx,
        &mut backend_tx,
        &mut backend_rx,
    )
    .await;
}

fn panel_ws_url(state: &AppState, path: &str) -> Option<url::Url> {
    state.api.as_ref()?.internal_ws_url(path).ok()
}

struct RelayAuthorization {
    bearer: String,
    expires_at: u64,
    lease: Option<SessionLease>,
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

fn session_protocol_valid(headers: &HeaderMap, session: &AuthorizedSession) -> bool {
    let protocols: Vec<_> = headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .collect();
    protocols.len() == 1
        && protocols[0].to_str().ok().is_some_and(|value| {
            let parts: Vec<_> = value.split(',').map(str::trim).collect();
            parts.len() == 2
                && parts[0] == "briareus.v1"
                && parts[1]
                    .strip_prefix("session.")
                    .is_some_and(|csrf| session.matches_csrf(csrf))
        })
}

fn authorize_session(
    session: AuthorizedSession,
    headers: &HeaderMap,
) -> Result<RelayAuthorization, StatusCode> {
    if !session_protocol_valid(headers, &session) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(RelayAuthorization {
        bearer: session.ticket,
        expires_at: session.principal.expires_at,
        lease: Some(session.lease),
    })
}

async fn authorize_bearer(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<RelayAuthorization, StatusCode> {
    let token = protocol_token(headers).ok_or(StatusCode::UNAUTHORIZED)?;
    if token.starts_with(TICKET_PREFIX) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let principal = state
        .auth
        .verify_token(&token)
        .await
        .map_err(|error| state.auth.token_failure_status(&error))?;
    Ok(RelayAuthorization {
        bearer: token,
        expires_at: principal.expires_at,
        lease: None,
    })
}

async fn authorize_relay(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<RelayAuthorization, StatusCode> {
    let session = match state.sessions.as_ref() {
        Some(sessions) => sessions.authorize(headers, false).await?,
        None => None,
    };
    match session {
        Some(session) => authorize_session(session, headers),
        None => authorize_bearer(state, headers).await,
    }
}

fn forwarded_authority(headers: &HeaderMap) -> (String, String) {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("https")
        .to_owned();
    (host, proto)
}

fn relay_configuration(
    state: &AppState,
    url: url::Url,
    origin: String,
    authorization: RelayAuthorization,
    headers: &HeaderMap,
) -> RelayConfig {
    let (host, proto) = forwarded_authority(headers);
    RelayConfig {
        backend_url: url.to_string(),
        bearer: authorization.bearer,
        origin,
        forwarded_host: host,
        forwarded_proto: proto,
        expires_at: authorization.expires_at,
        lease: authorization.lease,
        max_bytes: state.websocket_max_bytes,
    }
}

fn websocket_upgrade(upgrade: WebSocketUpgrade, configuration: RelayConfig) -> Response {
    upgrade
        .protocols(["briareus.v1"])
        .max_message_size(configuration.max_bytes)
        .max_frame_size(configuration.max_bytes)
        .on_upgrade(move |caller| relay(caller, configuration))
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
    let authorization = match authorize_relay(&state, &headers).await {
        Ok(authorization) => authorization,
        Err(status) => return status.into_response(),
    };
    let Some(url) = panel_ws_url(&state, target) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let configuration = relay_configuration(&state, url, origin, authorization, &headers);
    websocket_upgrade(upgrade, configuration)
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
