use super::*;

#[test]
fn projection_keeps_only_bounded_metadata() {
    let source = json!({"id":42,"occurred_at_ms":1798156800000_u64,
            "service":"analysis-g","tool":"project_read","phase":"finished",
            "mcp_outcome":"succeeded","http_status":200,"duration_ms":31.5,
            "arguments":{"token":"do-not-store"},"response":"secret"});
    let row = project_call("koba", &source).unwrap();
    assert_eq!(row["hand"], "analysis-g");
    assert_eq!(row["tool"], "project_read");
    assert_eq!(row["duration_ms"], 31.5);
    assert!(row.get("arguments").is_none());
    assert!(row.get("response").is_none());
    assert!(project_call("koba", &json!({"id":1,"tool":"invalid / name"})).is_none());
}

use super::super::{detail::Binding, journal::AuditTicket};
use briareus_oidc_verifier_rs::VerifiedPrincipal;

struct Projection {
    client: reqwest::Client,
    config: ClickHouseConfig,
    source: Source,
    cursor_file: PathBuf,
    cursor: u64,
}

fn principal() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "local".into(),
        username: "user".into(),
        client_id: "client".into(),
        display_name: "user".into(),
        roles: vec![],
        scopes: vec![],
        expires_at: u64::MAX,
    }
}

fn config() -> ClickHouseConfig {
    ClickHouseConfig {
        url: "http://127.0.0.1:56485".into(),
        node: format!("fixture-{}", rand::random::<u64>()),
        user: "briareus_mcp".into(),
        password: crate::config::test_clickhouse_password(),
    }
}
impl Projection {
    fn new(root: &std::path::Path) -> Self {
        Self::open(root, config())
    }
    fn open(root: &std::path::Path, config: ClickHouseConfig) -> Self {
        let journal = AuditJournal::open(root, 65536).unwrap();
        let details = DetailStore::configure(&config.node, Some("history")).unwrap();
        let mut source = Source {
            journal,
            details,
            pending: Default::default(),
            recovery_cursor: 0,
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let cursor_file = root.join("clickhouse.cursor");
        let cursor = source.resume(&cursor_file);
        Self {
            client,
            config,
            source,
            cursor_file,
            cursor,
        }
    }
    async fn flush(&mut self) {
        drain(
            &self.client,
            &mut self.source,
            &self.config,
            &self.cursor_file,
            &mut self.cursor,
        )
        .await
        .unwrap();
    }
    async fn view(&self, id: u64) -> Value {
        let summary = self.source.journal.tool_summary(id).await.unwrap().unwrap();
        lookup(&self.client, &self.config, id, &summary)
            .await
            .unwrap()
            .unwrap()
    }

    async fn begin(&self, service: &str) -> (AuditTicket, Binding) {
        let ticket = self
            .source
            .journal
            .begin(service, &principal(), &axum::http::Method::POST)
            .await
            .unwrap();
        let binding = self.source.details.bind(service, ticket.id()).unwrap();
        (ticket, binding)
    }

    async fn identify(&mut self, id: u64, tool: &str) {
        self.source.journal.identify(id, tool.into()).await.unwrap();
        self.flush().await;
    }
    async fn echo(&mut self) -> (u64, Value) {
        let (ticket, binding) = self.begin("fixture").await;
        let id = ticket.id();
        binding.request("echo",&json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"echo","arguments":{"command":"echo hi","token":"hidden"}}}));
        self.identify(id, "echo").await;
        let pending = self.view(id).await;
        assert_eq!(
            pending["request"]["value"]["params"]["arguments"]["command"],
            "echo hi"
        );
        assert!(!pending.to_string().contains("hidden"));

        let body = capture_echo(binding);
        ticket.complete(200, None).await.unwrap();
        self.flush().await;
        (id, body)
    }

    async fn expired_cache(&mut self) {
        let (other, pending) = self.begin("other").await;
        let other_id = other.id();
        pending.request(
            "read",
            &json!({"params":{"name":"read","arguments":{"file":"a.rs"}}}),
        );
        self.identify(other_id, "read").await;
        self.source.details = DetailStore::configure(&self.config.node, Some("history")).unwrap();
        other.complete(500, None).await.unwrap();
        self.flush().await;
        let other_view = self.view(other_id).await;
        assert_eq!(
            other_view["request"]["value"]["params"]["arguments"]["file"],
            "a.rs"
        );
    }
}

fn capture_echo(binding: Binding) -> Value {
    let mut capture = super::super::detail::ResponseCapture::new(
        super::super::result_stream::WireMode::Json,
        json!(9),
        binding,
    );
    let body = json!({"jsonrpc":"2.0","id":9,"result":{"content":[{"type":"text","text":"hello".repeat(20000)}]}});
    capture.chunk(body.to_string().as_bytes());
    capture.finish();

    body
}

#[tokio::test]
#[ignore = "requires a disposable local ClickHouse with the shipped schema"]
async fn history_clickhouse_roundtrip() {
    let dir = tempfile::tempdir().unwrap();

    let mut projection = Projection::new(dir.path());
    let (id, body) = projection.echo().await;
    projection.expired_cache().await;
    let Projection {
        client,
        config,
        source,
        ..
    } = projection;
    let journal = source.journal.clone();
    drop(source);
    assert_stored(&client, &config, &journal, id, body).await;
}

async fn assert_stored(
    client: &reqwest::Client,
    config: &ClickHouseConfig,
    journal: &AuditJournal,
    id: u64,
    body: Value,
) {
    let summary = journal.tool_summary(id).await.unwrap().unwrap();
    let stored = lookup(client, config, id, &summary).await.unwrap().unwrap();
    assert_eq!(stored["response"]["value"], body);
    let mut wrong = summary.clone();
    wrong["occurred_at_ms"] = json!(0);
    assert!(lookup(client, config, id, &wrong).await.unwrap().is_none());
}

#[tokio::test]
#[ignore = "requires a disposable local ClickHouse with the shipped schema"]
async fn history_clickhouse_restart_preserves_inflight_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut projection = Projection::new(dir.path());
    let (ticket, binding) = projection.begin("other").await;
    let id = ticket.id();
    let input = json!({"params":{"name":"read","arguments":{"file":"before.rs"}}});
    binding.request("read", &input);
    projection.identify(id, "read").await;
    assert_eq!(projection.view(id).await["request"]["value"], input);
    ticket.complete(500, None).await.unwrap();
    drop(binding);
    let config = projection.config;
    drop(projection.source);
    let mut reopened = Projection::open(dir.path(), config);
    assert!(reopened.cursor > id);
    reopened.flush().await;
    assert_eq!(reopened.view(id).await["request"]["value"], input);
}

#[test]
fn sampled_trace_columns_match_the_call_metadata() {
    let summary = json!({"id":7,"occurred_at_ms":1798156800000_u64,"service":"fixture","tool":"read","phase":"finished",
            "trace_id":"0123456789abcdef0123456789abcdef","span_id":"fedcba9876543210"});
    let row = project_call("fixture", &summary).unwrap();
    assert_eq!(row["trace_id"], summary["trace_id"]);
    assert_eq!(row["span_id"], summary["span_id"]);
}

#[test]
fn projected_ids_survive_replay_and_distinguish_reused_offsets() {
    let a = projected_call_id(0, 1_767_180_000_000);
    let b = projected_call_id(0, 1_767_180_000_001);
    assert_eq!(a, projected_call_id(0, 1_767_180_000_000));
    assert_ne!(a, b);
    assert_ne!(a, projected_call_id(1, 1_767_180_000_000));
    assert_ne!(a & (1 << 63), 0);
}

#[tokio::test]
async fn stale_cursor_recovers_empty_replaced_journal() {
    let dir = tempfile::tempdir().unwrap();
    let config = ClickHouseConfig {
        url: "http://127.0.0.1:1".into(),
        node: "fixture".into(),
        user: "fixture".into(),
        password: "unused".into(),
    };
    let mut projection = Projection::open(dir.path(), config);
    persist_cursor(&projection.cursor_file, 26_056_146).unwrap();
    projection.cursor = projection.source.resume(&projection.cursor_file);
    projection.flush().await;
    assert_eq!(projection.cursor, 0);
    assert_eq!(read_cursor(&projection.cursor_file).unwrap(), 0);
}

#[test]
fn cursor_is_replayable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clickhouse.cursor");
    assert_eq!(read_cursor(&path).unwrap(), 0);
    persist_cursor(&path, 8192).unwrap();
    assert_eq!(read_cursor(&path).unwrap(), 8192);
}
