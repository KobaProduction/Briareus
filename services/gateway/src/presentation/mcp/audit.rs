//! Passive, bounded inspection of MCP tool calls without MCP SDK ownership.
//! Observing a message never changes the bytes, sessions, or HTTP response.
use serde_json::Value;

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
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
}

#[derive(Clone, Default)]
pub(super) struct Observer {
    request: Vec<u8>,
    request_overflow: bool,
    request_id: Option<Value>,
    tool: Option<String>,
    response_json: Vec<u8>,
    response_overflow: bool,
    result: Option<ResultKind>,
    sse_line: Vec<u8>,
    sse_data: Vec<u8>,
    sse_overflow: bool,
    sse_mode: bool,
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
fn response_result(value: &Value, id: &Value) -> Option<ResultKind> {
    let o = value.as_object()?;
    if o.get("jsonrpc")?.as_str()? != "2.0" || o.get("id")? != id {
        return None;
    }
    if o.contains_key("error") {
        return Some(ResultKind::RpcError);
    }
    let result = o.get("result")?.as_object()?;
    if result.contains_key("isError") && result.get("isError").and_then(Value::as_bool).is_none() {
        return None;
    }
    Some(
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            ResultKind::ToolError
        } else {
            ResultKind::Succeeded
        },
    )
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
            return;
        }
        let parsed = serde_json::from_slice::<Value>(&self.request).ok();
        self.request.clear();
        let Some(value) = parsed else { return };
        let Some(object) = value.as_object() else {
            return;
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || object.get("method").and_then(Value::as_str) != Some("tools/call")
        {
            return;
        }
        let Some(id) = object.get("id").filter(|id| valid_id(id)) else {
            return;
        };
        let Some(name) = object
            .get("params")
            .and_then(|params| params.get("name"))
            .and_then(Value::as_str)
            .filter(|s| valid_name(s))
        else {
            return;
        };
        self.request_id = Some(id.clone());
        self.tool = Some(name.to_string());
    }

    pub(super) fn tool_name(&self) -> Option<String> {
        self.tool.clone()
    }

    pub(super) fn response_mode(&mut self, content_type: Option<&str>) -> bool {
        let kind = content_type
            .and_then(|type_| type_.split(';').next())
            .map(str::trim);
        self.sse_mode = kind.is_some_and(|v| v.eq_ignore_ascii_case("text/event-stream"));
        self.sse_mode || kind.is_some_and(|v| v.eq_ignore_ascii_case("application/json"))
    }

    fn match_response(&mut self, data: &[u8]) {
        if self.result.is_some() {
            return;
        }
        let Some(id) = &self.request_id else {
            return;
        };
        if let Ok(value) = serde_json::from_slice::<Value>(data) {
            self.result = response_result(&value, id);
        }
    }

    fn sse_complete_line(&mut self) {
        let end = self.sse_line.strip_suffix(b"\r").unwrap_or(&self.sse_line);
        if end.is_empty() {
            if !self.sse_overflow {
                let payload = std::mem::take(&mut self.sse_data);
                self.match_response(&payload);
            }
            self.sse_data.clear();
            self.sse_overflow = false;
        } else if let Some(value) = end.strip_prefix(b"data:") {
            let value = value.strip_prefix(b" ").unwrap_or(value);
            if !self.sse_overflow {
                if self.sse_data.len() + value.len() < MAX_RESPONSE_BYTES {
                    if !self.sse_data.is_empty() {
                        self.sse_data.push(b'\n');
                    }
                    self.sse_data.extend_from_slice(value);
                } else {
                    self.sse_data.clear();
                    self.sse_overflow = true;
                }
            }
        }
        self.sse_line.clear();
    }

    pub(super) fn response_chunk(&mut self, data: &[u8]) {
        if self.result.is_some() || self.request_id.is_none() {
            return;
        }
        if self.sse_mode {
            for &byte in data {
                if byte == b'\n' {
                    self.sse_complete_line();
                } else if !self.sse_overflow {
                    if self.sse_line.len() < MAX_RESPONSE_BYTES {
                        self.sse_line.push(byte);
                    } else {
                        self.sse_overflow = true;
                        self.sse_line.clear();
                    }
                }
            }
        } else if !self.response_overflow {
            if self.response_json.len().saturating_add(data.len()) > MAX_RESPONSE_BYTES {
                self.response_overflow = true;
                self.response_json.clear();
            } else {
                self.response_json.extend_from_slice(data);
            }
        }
    }

    pub(super) fn finish(mut self, status: u16, completed: bool) -> Option<ToolObservation> {
        self.tool.as_ref()?;
        if completed && status < 400 {
            if self.sse_mode {
                if !self.sse_line.is_empty() {
                    self.sse_complete_line();
                }
                if !self.sse_overflow && !self.sse_data.is_empty() {
                    let body = std::mem::take(&mut self.sse_data);
                    self.match_response(&body);
                }
            } else if !self.response_overflow {
                let body = std::mem::take(&mut self.response_json);
                self.match_response(&body);
            }
        }
        Some(ToolObservation {
            tool: self.tool?,
            outcome: if completed && status < 400 {
                self.result.unwrap_or(ResultKind::Unknown)
            } else {
                ResultKind::Unknown
            },
        })
    }
}

/// The probe lives with the response body. Premature client disconnect,
/// boundary invalidation or transport errors produce `unknown`, never success.
/// No data is sent to Control Panel and neither request nor response is altered.
pub(super) struct AuditTap {
    observer: std::sync::Arc<std::sync::Mutex<Observer>>,
    telemetry: crate::infrastructure::telemetry::GatewayTelemetry,
    service: String,
    started: std::time::Instant,
    status: u16,
    ended: bool,
    failed: bool,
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
        }
    }

    pub(super) fn observer(&self) -> std::sync::Arc<std::sync::Mutex<Observer>> {
        self.observer.clone()
    }

    pub(super) fn response(&mut self, status: u16, content_type: Option<&str>, encoded: bool) {
        self.status = status;
        let supported = !encoded
            && self
                .observer
                .lock()
                .is_ok_and(|mut observer| observer.response_mode(content_type));
        if !supported {
            self.failed = true;
        }
    }

    pub(super) fn observe(&mut self, item: &Result<axum::body::Bytes, reqwest::Error>) {
        match item {
            Ok(bytes) if !self.failed => {
                if let Ok(mut observer) = self.observer.lock() {
                    observer.response_chunk(bytes);
                }
            }
            Err(_) => self.failed = true,
            _ => {}
        }
    }

    pub(super) fn completed(&mut self) {
        self.ended = true;
    }

    pub(super) fn snapshot(&self) -> Option<ToolObservation> {
        self.observer
            .lock()
            .ok()?
            .clone()
            .finish(self.status, self.ended && !self.failed)
    }
}

impl Drop for AuditTap {
    fn drop(&mut self) {
        let Ok(mut observer) = self.observer.lock() else {
            return;
        };
        let snapshot = std::mem::take(&mut *observer);
        drop(observer);
        if let Some(result) = snapshot.finish(self.status, self.ended && !self.failed) {
            self.telemetry.record_mcp_tool_result(
                &self.service,
                self.status,
                self.started,
                &result.tool,
                result.outcome.name(),
            );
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
        ] {
            observer.request_chunk(chunk);
        }
        observer.request_complete();
        assert_eq!(observer.tool.as_deref(), Some("list_actions"));
        assert!(observer.request.is_empty());
    }

    #[test]
    fn json_result_is_classified_without_arguments_or_payload_retention() {
        for (result, expected) in [
            (
                r#"{"jsonrpc":"2.0","id":42,"result":{"content":[]}}"#,
                ResultKind::Succeeded,
            ),
            (
                r#"{"jsonrpc":"2.0","id":42,"result":{"isError":true,"content":[]}}"#,
                ResultKind::ToolError,
            ),
            (
                r#"{"jsonrpc":"2.0","id":42,"error":{"code":-32603,"message":"private"}}"#,
                ResultKind::RpcError,
            ),
            (
                r#"{"jsonrpc":"2.0","id":41,"result":{"isError":true}}"#,
                ResultKind::Unknown,
            ),
        ] {
            let mut probe = Observer::default();
            request(&mut probe);
            probe.response_mode(Some("application/json; charset=utf-8"));
            for chunk in result.as_bytes().chunks(7) {
                probe.response_chunk(chunk);
            }
            assert_eq!(probe.finish(200, true).unwrap().outcome, expected);
        }
    }

    #[test]
    fn sse_progress_and_splitting_are_not_mistaken_for_final_result() {
        let mut probe = Observer::default();
        request(&mut probe);
        probe.response_mode(Some("text/event-stream"));
        let stream = concat!(
            "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n",
            "id: random\r\nevent: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{\"isError\":true}}\r\n\r\n"
        );
        for chunk in stream.as_bytes().chunks(3) {
            probe.response_chunk(chunk);
        }
        assert_eq!(
            probe.finish(200, true).unwrap().outcome,
            ResultKind::ToolError
        );
    }

    #[test]
    fn oversized_request_and_response_and_incomplete_body_are_unknown() {
        let mut probe = Observer::default();
        probe.request_chunk(&vec![b'a'; MAX_REQUEST_BYTES + 1]);
        assert!(probe.finish(200, true).is_none());
        let mut probe = Observer::default();
        request(&mut probe);
        probe.response_chunk(&vec![b'b'; MAX_RESPONSE_BYTES + 1]);
        assert_eq!(
            probe.finish(200, true).unwrap().outcome,
            ResultKind::Unknown
        );
        let mut probe = Observer::default();
        request(&mut probe);
        probe.response_chunk(br#"{"jsonrpc":"2.0","id":42,"result":{}}"#);
        assert_eq!(
            probe.finish(200, false).unwrap().outcome,
            ResultKind::Unknown
        );
    }

    #[test]
    fn large_valid_tool_response_is_classified_without_false_unknown() {
        let mut probe = Observer::default();
        request(&mut probe);
        probe.response_mode(Some("application/json"));
        let response = format!(
            r#"{{"jsonrpc":"2.0","id":42,"result":{{"content":[{{"type":"text","text":"{}"}}],"isError":true}}}}"#,
            "a".repeat(32 * 1024)
        );
        for chunk in response.as_bytes().chunks(777) {
            probe.response_chunk(chunk);
        }
        assert_eq!(
            probe.finish(200, true).unwrap().outcome,
            ResultKind::ToolError
        );
    }

    #[test]
    fn sse_result_without_trailing_blank_line_is_classified() {
        let mut probe = Observer::default();
        request(&mut probe);
        probe.response_mode(Some("text/event-stream"));
        probe.response_chunk(
            br#"event: message
data: {"jsonrpc":"2.0","id":42,"result":{"isError":false}}"#,
        );
        assert_eq!(
            probe.finish(200, true).unwrap().outcome,
            ResultKind::Succeeded
        );
    }

    #[test]
    fn unrelated_notifications_do_not_create_tool_records() {
        let mut probe = Observer::default();
        probe.request_chunk(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        probe.request_complete();
        assert!(probe.finish(200, true).is_none());
    }
}
