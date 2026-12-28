use super::*;
use crate::{
    session_policy::{Configuration, Store},
    sessions::Sessions,
};
use std::{collections::HashMap, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    sync::Mutex,
};

fn resp_bulk(value: Option<String>) -> String {
    match value {
        Some(value) => format!("\x24{}\r\n{}\r\n", value.len(), value),
        None => "$-1\r\n".into(),
    }
}

async fn fake_resp_field(io: &mut BufReader<tokio::net::TcpStream>) -> Option<String> {
    let mut size = String::new();
    io.read_line(&mut size).await.ok().filter(|n| *n > 0)?;
    let len = size.trim().strip_prefix('$')?.parse::<usize>().ok()?;
    if len > 1024 {
        return None;
    }
    let mut bytes = vec![0; len + 2];
    io.read_exact(&mut bytes).await.ok()?;
    Some(String::from_utf8_lossy(&bytes[..len]).to_string())
}

async fn fake_resp_request(io: &mut BufReader<tokio::net::TcpStream>) -> Option<Vec<String>> {
    let mut line = String::new();
    io.read_line(&mut line).await.ok().filter(|n| *n > 0)?;
    let n = line.trim().strip_prefix('*')?.parse::<usize>().ok()?;
    let mut fields = Vec::new();
    for _ in 0..n {
        fields.push(fake_resp_field(io).await?);
    }
    Some(fields)
}

async fn fake_resp_set(data: &Mutex<HashMap<String, String>>, fields: &[String]) -> String {
    let mut values = data.lock().await;
    if fields.iter().any(|field| field.eq_ignore_ascii_case("NX"))
        && values.contains_key(&fields[1])
    {
        return "$-1\r\n".into();
    }
    values.insert(fields[1].clone(), fields[2].clone());
    "+OK\r\n".into()
}

async fn fake_resp_reply(data: &Mutex<HashMap<String, String>>, fields: &[String]) -> String {
    let command = fields
        .first()
        .map(String::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    match command.as_str() {
        "GET" => resp_bulk(data.lock().await.get(&fields[1]).cloned()),
        "GETDEL" => resp_bulk(data.lock().await.remove(&fields[1])),
        "SET" => fake_resp_set(data, fields).await,
        "PUBLISH" => ":1\r\n".into(),
        "PING" => "+PONG\r\n".into(),
        "AUTH" | "CLIENT" | "SELECT" => "+OK\r\n".into(),
        _ => "-ERR unexpected test command\r\n".into(),
    }
}

async fn serve_fake_connection(
    socket: tokio::net::TcpStream,
    data: Arc<Mutex<HashMap<String, String>>>,
) {
    let mut io = BufReader::new(socket);
    while let Some(fields) = fake_resp_request(&mut io).await {
        let reply = fake_resp_reply(&data, &fields).await;
        if io.get_mut().write_all(reply.as_bytes()).await.is_err() {
            break;
        }
    }
}

async fn serve_fake_valkey(
    listener: tokio::net::TcpListener,
    data: Arc<Mutex<HashMap<String, String>>>,
) {
    loop {
        let Ok((socket, _)) = listener.accept().await else {
            break;
        };
        tokio::spawn(serve_fake_connection(socket, data.clone()));
    }
}

async fn fake_valkey() -> (redis::Client, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client =
        redis::Client::open(format!("redis://{}/0", listener.local_addr().unwrap())).unwrap();
    let data = Arc::new(Mutex::new(HashMap::<String, String>::new()));
    let server = tokio::spawn(serve_fake_valkey(listener, data));
    (client, server)
}

#[tokio::test]
async fn user_consent_challenge_is_one_shot_and_binds_exact_mcp_arguments() {
    let (client, server) = fake_valkey().await;
    let state = ValkeyState::test_client(client, "fixture");
    let first = serde_json::json!({"label":"Agent review","rights":{"read":true}});
    let other = serde_json::json!({"label":"Different request","rights":{"read":true}});
    let nonce = state.issue_creation_challenge(&first).await.unwrap();
    assert!(
        !state
            .consume_creation_challenge(&nonce, &other)
            .await
            .unwrap()
    );
    assert!(
        !state
            .consume_creation_challenge(&nonce, &first)
            .await
            .unwrap()
    );
    server.abort();
}

#[tokio::test]
async fn approved_consent_challenge_is_consumed_once() {
    let (client, server) = fake_valkey().await;
    let state = ValkeyState::test_client(client, "fixture");
    let request = serde_json::json!({"label":"Agent review","rights":{"read":true}});
    let nonce = state.issue_creation_challenge(&request).await.unwrap();
    assert!(
        state
            .consume_creation_challenge(&nonce, &request)
            .await
            .unwrap()
    );
    assert!(
        !state
            .consume_creation_challenge(&nonce, &request)
            .await
            .unwrap()
    );
    server.abort();
}

#[tokio::test]
async fn unavailable_valkey_blocks_new_approvals() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let client = redis::Client::open(format!("redis://{address}/0")).unwrap();
    let runtime = ValkeyState::test_client(client, "fixture");
    assert!(matches!(
        runtime.attempted("bs_fixture").await,
        Err(StateError::Unavailable)
    ));
    assert!(matches!(
        runtime.mark_attempt("bs_fixture").await,
        Err(StateError::Unavailable)
    ));
}

async fn assert_durable_history_and_exclusive_reservation(client: redis::Client) -> ValkeyState {
    let runtime = ValkeyState::test_client(client.clone(), "fixture");
    assert!(!runtime.attempted("bs_deadbeef").await.unwrap());
    runtime.mark_attempt("bs_deadbeef").await.unwrap();
    drop(runtime);
    let restarted = ValkeyState::test_client(client, "fixture");
    assert!(restarted.attempted("bs_deadbeef").await.unwrap());
    assert!(!restarted.attempted("bs_other").await.unwrap());
    let concurrent = restarted.clone();
    let (one, two) = tokio::join!(
        restarted.reserve_initial_attempt("bs_concurrent"),
        concurrent.reserve_initial_attempt("bs_concurrent"),
    );
    assert_ne!(
        one.unwrap(),
        two.unwrap(),
        "only one concurrent initial Chrome connection is admitted"
    );
    restarted
}

async fn seeded_sqlite_pool() -> sqlx::SqlitePool {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
        .execute(&pool).await.unwrap();
    let policy = Configuration {
        agent_session_creation_enabled: true,
        ..Configuration::default()
    };
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind(serde_json::to_string(&policy).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    pool
}

async fn configured_store() -> (Store, String) {
    let store = Store::Sqlite(seeded_sqlite_pool().await);
    let session = store.create_session("Review".into(), None).await.unwrap();
    let mut config = store.read().await.unwrap();
    config.external_mcp_url = "http://127.0.0.1:1/mcp".into();
    store.replace(config).await.unwrap();
    (store, session.id)
}

async fn assert_legacy_cannot_create_group(runtime: &ValkeyState, store: &Store) {
    let legacy =
        crate::external::External::new(crate::external::PolicyClient::managed(store.clone()))
            .guarded_legacy(runtime.clone(), store.clone());
    assert!(matches!(
        legacy.connect().await,
        Err(crate::external::ExternalError::ManagedSessionRequired)
    ));
    assert!(!runtime.attempted("legacy").await.unwrap());
    assert!(matches!(
        legacy.reset().await,
        Err(crate::external::ExternalError::ManagedSessionRequired)
    ));
}

async fn assert_named_group_survives_restart(runtime: ValkeyState, store: Store, id: &str) {
    let sessions = Sessions::new(store.clone()).with_runtime(runtime.clone());
    let _ = sessions.connect(id).await.unwrap();
    assert!(runtime.attempted(id).await.unwrap());
    assert!(!store.read().await.unwrap().sessions[0].connection_armed);
    let recreated = Sessions::new(store).with_runtime(runtime);
    assert_eq!(
        recreated.status(id).await.unwrap()["connection_state"],
        "previous_group_may_exist"
    );
    let _ = recreated.connect(id).await.unwrap();
}

#[tokio::test]
async fn attempts_survive_hand_client_recreation_and_new_connections_are_globally_admitted() {
    let (client, server) = fake_valkey().await;
    let restarted = assert_durable_history_and_exclusive_reservation(client).await;
    let (store, id) = configured_store().await;
    assert_legacy_cannot_create_group(&restarted, &store).await;
    assert_named_group_survives_restart(restarted, store, &id).await;
    server.abort();
}
