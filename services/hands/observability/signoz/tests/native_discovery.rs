//! Real SigNoz binary against a disposable in-process Valkey RESP fixture.
//! Equivalent to the historical Python discovery/lease lifecycle contract.
#![cfg(unix)]
#[path = "../../../../../shared/provider-accounts/tests/support/ephemeral.rs"]
mod owner_pg;
use briareus_provider_accounts::ProviderHand;

use serde_json::{Value, json};
use std::{
    net::TcpListener as StdListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::sleep,
};

const SECRET: &str = "fixture-valkey-secret";
const INVENTORY: &str = "briareus:v1:services:production:inventory:signoz";
const LEASE_PREFIX: &str = "briareus:v1:services:production:lease:signoz:";

fn unused_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn resp_length(line: &str, prefix: char) -> usize {
    line.strip_prefix(prefix)
        .expect("RESP header prefix")
        .trim()
        .parse()
        .expect("RESP header length")
}

async fn read_bulk(reader: &mut BufReader<TcpStream>) -> std::io::Result<String> {
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let length = resp_length(&line, '$');
    let mut bytes = vec![0; length + 2];
    reader.read_exact(&mut bytes).await?;
    assert!(bytes.ends_with(b"\r\n"), "RESP bulk terminator");
    bytes.truncate(length);
    Ok(String::from_utf8(bytes).unwrap())
}

fn fake_reply(command: &[String]) -> &'static [u8] {
    match command.first().map(String::as_str) {
        Some("AUTH") if command == ["AUTH", "default", SECRET] => b"+OK\r\n",
        Some("SET") if command.len() >= 3 => b"+OK\r\n",
        Some("DEL") if command.len() == 2 => b":1\r\n",
        _ => b"-ERR invalid fixture command\r\n",
    }
}

async fn serve_fake_client(socket: TcpStream, calls: Arc<Mutex<Vec<Vec<String>>>>) {
    let mut reader = BufReader::new(socket);
    while let Ok(Some(command)) = read_command(&mut reader).await {
        let reply = fake_reply(&command);
        calls.lock().unwrap().push(command);
        if reader.get_mut().write_all(reply).await.is_err() {
            break;
        }
    }
}

async fn serve_fake_valkey(listener: TcpListener, calls: Arc<Mutex<Vec<Vec<String>>>>) {
    while let Ok((socket, _)) = listener.accept().await {
        let calls = Arc::clone(&calls);
        tokio::spawn(serve_fake_client(socket, calls));
    }
}

async fn read_command(reader: &mut BufReader<TcpStream>) -> std::io::Result<Option<Vec<String>>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let count = resp_length(&line, '*');
    let mut command = Vec::with_capacity(count);
    for _ in 0..count {
        command.push(read_bulk(reader).await?);
    }
    Ok(Some(command))
}

struct FakeValkey {
    port: u16,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    server: JoinHandle<()>,
}
impl Drop for FakeValkey {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl FakeValkey {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let server = tokio::spawn(serve_fake_valkey(listener, Arc::clone(&calls)));
        Self {
            port,
            calls,
            server,
        }
    }
    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
}

fn spawn_signoz(owner: &owner_pg::PgTestFixture, valkey_port: u16) -> (Process, u16) {
    let port = unused_port();
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-signoz"));
    command
        .env_clear()
        .envs(owner.envs())
        .env("BRIAREUS_SERVICE_TOKEN", "synthetic-panel-token")
        .env("RUST_MCP_DISCOVERY_ENABLED", "true")
        .env("VALKEY_URL", format!("redis://127.0.0.1:{valkey_port}/0"))
        .env("VALKEY_USERNAME", "default")
        .env("VALKEY_PASSWORD", SECRET)
        .env("VALKEY_NAMESPACE", "briareus:v1")
        .env("DEPLOYMENT_ENVIRONMENT", "production")
        .env("PORT", port.to_string())
        .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*")
        .env("OTEL_ENDPOINT", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    (Process(command.spawn().unwrap()), port)
}

fn discovery_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap()
}

async fn discovery_health(process: &mut Process, port: u16) -> Value {
    let client = discovery_client();
    let url = format!("http://127.0.0.1:{port}/health/discovery");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "SigNoz process exited before discovery readiness"
        );
        if let Ok(response) = client.get(&url).send().await
            && response.status().is_success()
        {
            return response.json().await.unwrap();
        }
        assert!(Instant::now() < deadline, "discovery readiness timed out");
        sleep(Duration::from_millis(50)).await;
    }
}

fn assert_inventory(calls: &[Vec<String>]) {
    assert!(
        calls
            .iter()
            .any(|call| call == &["AUTH", "default", SECRET])
    );
    let inventory = calls
        .iter()
        .find(|call| {
            call.first().map(String::as_str) == Some("SET")
                && call.get(1).map(String::as_str) == Some(INVENTORY)
        })
        .expect("inventory registration");
    assert_eq!(
        serde_json::from_str::<Value>(&inventory[2]).unwrap(),
        json!({"id":"signoz","name":"SigNoz","group":"observability"})
    );
}

async fn wait_for_discovery(process: &mut Process, port: u16) {
    let health = discovery_health(process, port).await;
    assert_eq!(
        health,
        json!({
            "service":{"id":"signoz","name":"SigNoz","group":"observability"},
            "environment":"production","ready":true
        })
    );
}

fn registry_lease_key(calls: &[Vec<String>]) -> String {
    assert_inventory(calls);
    let lease = calls
        .iter()
        .find(|call| {
            call.first().map(String::as_str) == Some("SET")
                && call.get(1).is_some_and(|key| key.starts_with(LEASE_PREFIX))
        })
        .expect("initial service lease");
    assert_eq!(&lease[2..], ["1", "EX", "20"]);
    lease[1].clone()
}

async fn wait_for_renewal(fake: &FakeValkey, lease_key: &str) {
    let deadline = Instant::now() + Duration::from_secs(9);
    loop {
        let count = fake
            .calls()
            .iter()
            .filter(|c| {
                c.first().map(String::as_str) == Some("SET")
                    && c.get(1).is_some_and(|key| key == lease_key)
            })
            .count();
        if count >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "service lease was not renewed");
        sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_withdrawal(fake: &FakeValkey, lease_key: &str) {
    let deadline = Instant::now() + Duration::from_secs(9);
    loop {
        if fake.calls().iter().any(|c| c == &["DEL", lease_key]) {
            break;
        }
        assert!(Instant::now() < deadline, "service lease was not withdrawn");
        sleep(Duration::from_millis(50)).await;
    }
}

async fn terminate_and_verify(process: &mut Process, fake: &FakeValkey, lease_key: &str) {
    // SAFETY: this PID belongs to the currently running synthetic child.
    let signaled = unsafe { libc::kill(process.0.id() as i32, libc::SIGTERM) };
    assert_eq!(signaled, 0);
    wait_for_withdrawal(fake, lease_key).await;
    let deadline = Instant::now() + Duration::from_secs(6);
    while process.0.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "SigNoz did not exit after SIGTERM"
        );
        sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn real_resp_auth_inventory_renewal_and_graceful_withdraw() {
    let fake = FakeValkey::start().await;
    let owner = owner_pg::PgTestFixture::start(ProviderHand::Signoz, None).await;
    let (mut process, port) = spawn_signoz(&owner, fake.port);
    wait_for_discovery(&mut process, port).await;
    let lease_key = registry_lease_key(&fake.calls());
    wait_for_renewal(&fake, &lease_key).await;
    terminate_and_verify(&mut process, &fake, &lease_key).await;
}
