//! Passive, bounded inspection of MCP tool calls without MCP SDK ownership.
//! Observing a message never changes the bytes, sessions, or HTTP response.
use crate::infrastructure::telemetry::McpToolTelemetry;
use serde_json::Value;

use super::result_stream::{ResultStream, WireMode};

const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_NAME_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ResultKind {
    Succeeded,
    ToolError,
    RpcError,
    Unknown,
}
impl ResultKind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::ToolError => "tool_error",
            Self::RpcError => "rpc_error",
            Self::Unknown => "unknown",
        }
    }
}

/// The public transport remains opaque. These are only observed values, never
/// inputs to authorization, dispatch, retry, or session state transitions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ToolObservation {
    pub(super) tool: String,
    pub(super) outcome: ResultKind,
    pub(super) trace: Option<(String, String)>,
}

#[derive(Clone, Default)]
pub(super) struct Observer {
    request: Vec<u8>,
    request_overflow: bool,
    request_id: Option<Value>,
    tool: Option<String>,
    binding: Option<super::detail::Binding>,
    detail_requested: bool,
}

pub(super) fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_NAME_BYTES
        && s.bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-' | b'.'))
}
fn valid_id(id: &Value) -> bool {
    match id {
        Value::String(s) => !s.is_empty() && s.len() <= 64,
        Value::Number(_) => true,
        _ => false,
    }
}
fn observed_tool_call(value: &Value) -> Option<(Value, String)> {
    let object = value.as_object()?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || object.get("method").and_then(Value::as_str) != Some("tools/call")
    {
        return None;
    }
    let id = object.get("id").filter(|id| valid_id(id))?.clone();
    let name = object.get("params")?.get("name")?.as_str()?.to_owned();
    valid_name(&name).then_some((id, name))
}

impl Observer {
    pub(super) fn request_chunk(&mut self, data: &[u8]) {
        if self.request_overflow {
            return;
        }
        if self.request.len().saturating_add(data.len()) > MAX_REQUEST_BYTES {
            self.request.clear();
            self.request_overflow = true;
        } else {
            self.request.extend_from_slice(data);
        }
    }

    // Parse once, at end-of-body. Per-chunk JSON parsing would be quadratic
    // for malicious clients streaming one byte at a time.
    pub(super) fn request_complete(&mut self) {
        if self.request_overflow {
            // Preserve a bounded audit entry even when a large MCP argument
            // exceeds the envelope inspection budget. Never retain payload.
            self.tool = Some("oversized_request".into());
            self.request.clear();
            return;
        }
        let parsed = serde_json::from_slice::<Value>(&self.request).ok();
        self.request.clear();
        if let Some(value) = parsed {
            self.observe_request(&value);
        }
    }

    fn observe_request(&mut self, value: &Value) {
        let Some((id, name)) = observed_tool_call(value) else {
            return;
        };
        self.detail_requested = self
            .binding
            .as_ref()
            .is_some_and(|binding| binding.request(&name, value));
        self.request_id = Some(id);
        self.tool = Some(name);
    }

    pub(super) fn tool_name(&self) -> Option<String> {
        self.tool.clone()
    }
}

/// Audits the validated JSON-RPC envelope while relaying all bytes unchanged.
/// Large image and structured payload fields are discarded by the streaming
/// decoder; only a bounded status is committed to the protected journal.
pub(super) struct AuditTap {
    observer: std::sync::Arc<std::sync::Mutex<Observer>>,
    telemetry: crate::infrastructure::telemetry::GatewayTelemetry,
    service: String,
    started: std::time::Instant,
    status: u16,
    ended: bool,
    failed: bool,
    stream: Option<ResultStream>,
    capture: Option<super::detail::ResponseCapture>,
    recorded: bool,
}

fn response_wire_mode(content_type: Option<&str>) -> Option<WireMode> {
    let media_type = content_type
        .and_then(|value| value.split(';').next())
        .map(str::trim)?;
    if media_type.eq_ignore_ascii_case("application/json") {
        return Some(WireMode::Json);
    }
    if media_type.eq_ignore_ascii_case("text/event-stream") {
        return Some(WireMode::Sse);
    }
    None
}

impl AuditTap {
    pub(super) fn new(
        telemetry: crate::infrastructure::telemetry::GatewayTelemetry,
        service: String,
    ) -> Self {
        Self {
            observer: Default::default(),
            telemetry,
            service,
            started: std::time::Instant::now(),
            status: 0,
            ended: false,
            failed: false,
            stream: None,
            capture: None,
            recorded: false,
        }
    }

    pub(super) fn bind_details(&mut self, binding: Option<super::detail::Binding>) {
        if let Ok(mut probe) = self.observer.lock() {
            probe.binding = binding;
        }
    }

    pub(super) fn observer(&self) -> std::sync::Arc<std::sync::Mutex<Observer>> {
        self.observer.clone()
    }

    fn start_response_stream(&mut self, mode: WireMode) {
        let id = self
            .observer
            .lock()
            .ok()
            .and_then(|probe| probe.request_id.clone());
        if let Some(id) = id {
            self.capture = self
                .observer
                .lock()
                .ok()
                .and_then(|probe| probe.binding.clone().filter(|_| probe.detail_requested))
                .map(|binding| super::detail::ResponseCapture::new(mode, id.clone(), binding));
            self.stream = Some(ResultStream::start(mode, id));
        }
    }

    pub(super) fn response(&mut self, status: u16, content_type: Option<&str>, encoded: bool) {
        self.status = status;
        let Some(mode) = response_wire_mode(content_type) else {
            self.failed = true;
            return;
        };
        if encoded {
            self.failed = true;
            return;
        }
        self.start_response_stream(mode);
    }

    pub(super) async fn observe(&mut self, item: &Result<axum::body::Bytes, reqwest::Error>) {
        match item {
            Ok(bytes) if !self.failed => {
                if let Some(capture) = self.capture.as_mut() {
                    capture.chunk(bytes);
                }
                if let Some(stream) = &self.stream
                    && stream.chunk(bytes.clone()).await.is_err()
                {
                    self.failed = true;
                }
            }
            Err(_) => self.failed = true,
            _ => {}
        }
    }

    pub(super) fn completed(&mut self) {
        self.ended = true;
    }

    pub(super) async fn snapshot(&mut self) -> Option<ToolObservation> {
        let tool = self.observer.lock().ok()?.tool_name()?;
        let outcome = self.finish_outcome().await;
        if self.ended
            && (outcome != ResultKind::Unknown
                || self.capture.as_ref().is_some_and(|c| c.history()))
            && let Some(capture) = self.capture.take()
        {
            capture.finish();
        }
        let trace = self.record(&tool, outcome);
        Some(ToolObservation {
            tool,
            outcome,
            trace,
        })
    }
    async fn finish_outcome(&mut self) -> ResultKind {
        let stream = self.stream.take();
        if self.ended && !self.failed && self.status < 400 {
            match stream {
                Some(stream) => stream.finish().await,
                None => None,
            }
        } else {
            None
        }
        .unwrap_or(ResultKind::Unknown)
    }

    fn record(&mut self, tool: &str, outcome: ResultKind) -> Option<(String, String)> {
        if std::mem::replace(&mut self.recorded, true) {
            return None;
        }
        self.telemetry.record_mcp_tool_result(McpToolTelemetry {
            service: &self.service,
            status: self.status,
            started: self.started,
            tool,
            outcome: outcome.name(),
        })
    }
}

impl Drop for AuditTap {
    fn drop(&mut self) {
        if self.recorded {
            return;
        }
        let tool = self
            .observer
            .lock()
            .ok()
            .and_then(|probe| probe.tool_name());
        if let Some(tool) = tool {
            self.record(&tool, ResultKind::Unknown);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(observer: &mut Observer) {
        for chunk in [
            b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"tools/call\",\"params\":{\"name\":\"list_actions\",\"arguments\":{\"secret\":\"".as_slice(),
            b"never-audit\"}}}".as_slice(),
        ] { observer.request_chunk(chunk); }
        observer.request_complete();
        assert_eq!(observer.tool_name().as_deref(), Some("list_actions"));
        assert!(observer.request.is_empty());
    }

    #[test]
    fn oversized_request_remains_visible_without_retaining_arguments() {
        let mut probe = Observer::default();
        probe.request_chunk(&vec![b'x'; MAX_REQUEST_BYTES + 1]);
        probe.request_complete();
        assert_eq!(probe.tool_name().as_deref(), Some("oversized_request"));
        assert!(probe.request.is_empty());
    }

    async fn assert_result_contract(result: &str, expected: Option<ResultKind>) {
        let mut probe = Observer::default();
        request(&mut probe);
        let stream = ResultStream::start(WireMode::Json, probe.request_id.unwrap());
        for bytes in result.as_bytes().chunks(7) {
            stream
                .chunk(axum::body::Bytes::copy_from_slice(bytes))
                .await
                .unwrap();
        }
        assert_eq!(stream.finish().await, expected);
    }

    async fn assert_result_cases(cases: &[(&str, Option<ResultKind>)]) {
        for (result, expected) in cases {
            assert_result_contract(result, *expected).await;
        }
    }

    fn result_cases() -> [(&'static str, Option<ResultKind>); 4] {
        [
            (
                r#"{"jsonrpc":"2.0","id":42,"result":{"content":[]}}"#,
                Some(ResultKind::Succeeded),
            ),
            (
                r#"{"jsonrpc":"2.0","id":42,"result":{"isError":true,"content":[]}}"#,
                Some(ResultKind::ToolError),
            ),
            (
                r#"{"jsonrpc":"2.0","id":42,"error":{"code":-32603,"message":"private"}}"#,
                Some(ResultKind::RpcError),
            ),
            (
                r#"{"jsonrpc":"2.0","id":41,"result":{"isError":true}}"#,
                None,
            ),
        ]
    }

    #[tokio::test]
    async fn result_contract_has_exact_success_tool_error_and_rpc_error() {
        assert_result_cases(&result_cases()).await;
    }

    #[test]
    fn notifications_are_not_tool_calls() {
        let mut probe = Observer::default();
        probe.request_chunk(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        probe.request_complete();
        assert!(probe.tool_name().is_none());
    }
}
