//! Bounded-memory observation of MCP JSON-RPC results, independent of payload size.
//! No tool output or SSE event body is retained in the durable audit.
use std::io::{self, BufRead, BufReader, Read};

use axum::body::Bytes;
use serde::Deserialize;
use serde_json::Value;
use tokio::{sync::mpsc, task::JoinHandle};

use super::audit::ResultKind;

const MAX_IN_FLIGHT_CHUNKS: usize = 8;
const MAX_CHUNK_BYTES: usize = 32 * 1024;
const MAX_ACTIVE_PARSERS: usize = 64;
static PARSER_PERMITS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(MAX_ACTIVE_PARSERS);

#[derive(Clone, Copy)]
pub(super) enum WireMode {
    Json,
    Sse,
}

/// The producer waits only when the bounded parser queue is full. No response
/// body is buffered or modified, even for large screenshots and result arrays.
pub(super) struct ResultStream {
    sender: mpsc::Sender<Bytes>,
    parser: JoinHandle<Option<ResultKind>>,
}

impl ResultStream {
    pub(super) fn start(mode: WireMode, id: Value) -> Self {
        let (sender, receiver) = mpsc::channel(MAX_IN_FLIGHT_CHUNKS);
        let parser = tokio::spawn(async move {
            let _slot = PARSER_PERMITS.acquire().await.ok()?;
            tokio::task::spawn_blocking(move || classify(receiver, mode, &id))
                .await
                .ok()
                .flatten()
        });
        Self { sender, parser }
    }

    pub(super) async fn chunk(&self, bytes: Bytes) -> Result<(), ()> {
        for part in bytes.chunks(MAX_CHUNK_BYTES) {
            self.sender
                .send(Bytes::copy_from_slice(part))
                .await
                .map_err(|_| ())?;
        }
        Ok(())
    }

    pub(super) async fn finish(self) -> Option<ResultKind> {
        drop(self.sender);
        self.parser.await.ok().flatten()
    }
}

struct ChunkReader {
    receiver: mpsc::Receiver<Bytes>,
    current: Bytes,
}

impl Read for ChunkReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.current.is_empty() {
            let Some(bytes) = self.receiver.blocking_recv() else {
                return Ok(0);
            };
            self.current = bytes;
        }
        let n = out.len().min(self.current.len());
        out[..n].copy_from_slice(&self.current.split_to(n));
        Ok(n)
    }
}

#[derive(Deserialize)]
struct RpcEnvelope {
    jsonrpc: Option<String>,
    id: Option<Value>,
    result: Option<ToolResult>,
    error: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolResult {
    is_error: Option<bool>,
    result_type: Option<String>,
}

fn valid_rpc_envelope(message: &RpcEnvelope, id: &Value) -> bool {
    message.jsonrpc.as_deref() == Some("2.0") && message.id.as_ref() == Some(id)
}

fn classify_tool_result(result: ToolResult) -> Option<ResultKind> {
    if result
        .result_type
        .as_deref()
        .is_some_and(|kind| kind != "complete")
    {
        return None;
    }
    Some(if result.is_error == Some(true) {
        ResultKind::ToolError
    } else {
        ResultKind::Succeeded
    })
}

fn outcome(message: RpcEnvelope, id: &Value) -> Option<ResultKind> {
    if !valid_rpc_envelope(&message, id) || (message.error.is_some() && message.result.is_some()) {
        return None;
    }
    if message.error.is_some() {
        return Some(ResultKind::RpcError);
    }
    classify_tool_result(message.result?)
}

fn classify(receiver: mpsc::Receiver<Bytes>, mode: WireMode, id: &Value) -> Option<ResultKind> {
    let source = ChunkReader {
        receiver,
        current: Bytes::new(),
    };
    match mode {
        WireMode::Json => inspect_json(source, id),
        WireMode::Sse => inspect_events(SseDataReader::new(source), id),
    }
}

fn inspect_json(reader: impl Read, id: &Value) -> Option<ResultKind> {
    let mut messages = serde_json::Deserializer::from_reader(reader).into_iter::<RpcEnvelope>();
    let result = outcome(messages.next()?.ok()?, id)?;
    if messages.next().is_some() {
        return None;
    }
    Some(result)
}

fn inspect_events(reader: impl Read, id: &Value) -> Option<ResultKind> {
    let messages = serde_json::Deserializer::from_reader(reader).into_iter::<RpcEnvelope>();
    let mut result = None;
    for message in messages {
        let event = outcome(message.ok()?, id);
        if let Some(kind) = event
            && result.replace(kind).is_some()
        {
            return None;
        }
    }
    result
}

/// SSE framing is stripped incrementally; only `data:` bytes reach the JSON
/// reader. Large single-line Base64 values do not require a growing line Vec.
struct SseDataReader<R: Read> {
    inner: BufReader<R>,
    state: SseLineState,
    prefix: usize,
}

#[derive(Clone, Copy)]
enum SseLineState {
    Start,
    LeadingSpace,
    Data,
    Skip,
}

impl<R: Read> SseDataReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner: BufReader::new(inner),
            state: SseLineState::Start,
            prefix: 0,
        }
    }

    fn next_byte(&mut self) -> io::Result<Option<u8>> {
        let buf = self.inner.fill_buf()?;
        let Some(&byte) = buf.first() else {
            return Ok(None);
        };
        self.inner.consume(1);
        Ok(Some(byte))
    }

    fn accept(&mut self, byte: u8) -> Option<u8> {
        if byte == b'\n' {
            let data = matches!(self.state, SseLineState::LeadingSpace | SseLineState::Data);
            self.state = SseLineState::Start;
            self.prefix = 0;
            return data.then_some(b'\n');
        }
        match self.state {
            SseLineState::Data => Some(byte),
            SseLineState::Skip => None,
            SseLineState::LeadingSpace => {
                self.state = SseLineState::Data;
                (byte != b' ').then_some(byte)
            }
            SseLineState::Start => self.detect_prefix(byte),
        }
    }

    fn detect_prefix(&mut self, byte: u8) -> Option<u8> {
        const PREFIX: &[u8] = b"data:";
        if PREFIX.get(self.prefix) == Some(&byte) {
            self.prefix += 1;
            if self.prefix == PREFIX.len() {
                self.state = SseLineState::LeadingSpace;
            }
        } else {
            self.state = SseLineState::Skip;
        }
        None
    }
}

impl<R: Read> Read for SseDataReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut count = 0;
        while count < out.len() {
            let Some(byte) = self.next_byte()? else {
                break;
            };
            if let Some(value) = self.accept(byte) {
                out[count] = value;
                count += 1;
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn probe(mode: WireMode, response: &str, chunk: usize) -> Option<ResultKind> {
        let stream = ResultStream::start(mode, Value::from(42));
        for bytes in response.as_bytes().chunks(chunk) {
            stream.chunk(Bytes::copy_from_slice(bytes)).await.unwrap();
        }
        stream.finish().await
    }

    #[tokio::test]
    async fn large_coolify_response_with_duplicated_text_and_structured_data() {
        let items = vec![
            serde_json::json!({"name":"demo","status":"running","labels":"x".repeat(900)});
            80
        ];
        let response = serde_json::json!({"jsonrpc":"2.0","id":42,
            "result":{"content":[{"type":"text","text":serde_json::to_string(&items).unwrap()}],
            "structuredContent":{"result":items},"isError":false}})
        .to_string();
        assert!(response.len() > 100_000);
        assert_eq!(
            probe(WireMode::Json, &response, 127).await,
            Some(ResultKind::Succeeded)
        );
    }

    #[tokio::test]
    async fn large_appium_image_and_tool_error_are_both_bounded_memory() {
        let image = "a".repeat(2 * 1024 * 1024);
        let ok = format!(
            r#"{{"jsonrpc":"2.0","id":42,"result":{{"content":[{{"type":"image","data":"{image}","mimeType":"image/png"}}],"isError":false}}}}"#
        );
        assert_eq!(
            probe(WireMode::Json, &ok, ok.len()).await,
            Some(ResultKind::Succeeded)
        );
        let failure = ok.replace("\"isError\":false", "\"isError\":true");
        assert_eq!(
            probe(WireMode::Json, &failure, 8191).await,
            Some(ResultKind::ToolError)
        );
    }

    #[tokio::test]
    async fn large_sse_message_follows_notifications_and_preserves_outcome() {
        let payload = format!(
            r#"{{"jsonrpc":"2.0","id":42,"result":{{"content":[{{"type":"text","text":"{}"}}],"isError":true}}}}"#,
            "z".repeat(100_000)
        );
        let response = format!(
            "event: message\r\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}}\r\n\r\nevent: message\r\ndata: {payload}\r\n\r\n"
        );
        assert_eq!(
            probe(WireMode::Sse, &response, 3).await,
            Some(ResultKind::ToolError)
        );
    }

    #[tokio::test]
    async fn concurrent_large_result_readers_drain_without_unknown_outcomes() {
        let response = Bytes::from_static(
            br#"{"jsonrpc":"2.0","id":42,"result":{"isError":false,"content":[]}}"#,
        );
        let tasks = (0..72)
            .map(|_| {
                let response = response.clone();
                tokio::spawn(async move {
                    let reader = ResultStream::start(WireMode::Json, Value::from(42));
                    reader.chunk(response).await.unwrap();
                    reader.finish().await
                })
            })
            .collect::<Vec<_>>();
        for task in tasks {
            assert_eq!(task.await.unwrap(), Some(ResultKind::Succeeded));
        }
    }

    #[tokio::test]
    async fn invalid_json_or_wrong_id_never_becomes_success() {
        let wrong = r#"{"jsonrpc":"2.0","id":7,"result":{"isError":false}}"#;
        assert_eq!(probe(WireMode::Json, wrong, 5).await, None);
        let truncated = r#"{"jsonrpc":"2.0","id":42,"result":{"content":["#;
        assert_eq!(probe(WireMode::Json, truncated, 5).await, None);
    }
}
