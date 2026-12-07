//! Real SigNoz binary against a disposable in-process Valkey RESP fixture.
//! Equivalent to the historical Python discovery/lease lifecycle contract.
#![cfg(unix)]
#[path = "../../../../../shared/owner-accounts/tests/support/ephemeral.rs"]
mod owner_pg;
use briareus_owner_accounts::Owner;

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

async fn read_command(reader: &mut BufReader<TcpStream>) -> std::io::Result<Option<Vec<String>>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let count: usize = line
        .strip_prefix('*')
        .expect("RESP array header")
        .trim()
        .parse()
        .unwrap();
    let mut command = Vec::with_capacity(count);
    for _ in 0..count {
        line.clear();
        reader.read_line(&mut line).await?;
        let len: usize = line
            .strip_prefix('$')
            .expect("RESP bulk header")
            .trim()
            .parse()
            .unwrap();
        let mut bytes = vec![0; len + 2];
        reader.read_exact(&mut bytes).await?;
        assert!(bytes.ends_with(b"\r\n"), "RESP bulk terminator");
        bytes.truncate(len);
        command.push(String::from_utf8(bytes).unwrap());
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
        let observed = Arc::clone(&calls);
        let server = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let observed = Arc::clone(&observed);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(socket);
                    while let Ok(Some(command)) = read_command(&mut reader).await {
                        let answer: &[u8] = match command.first().map(String::as_str) {
                            Some("AUTH") if command == ["AUTH", "default", SECRET] => b"+OK\r\n",
                            Some("SET") if command.len() >= 3 => b"+OK\r\n",
                            Some("DEL") if command.len() == 2 => b":1\r\n",
                            _ => b"-ERR invalid fixture command\r\n",
                        };
                        observed.lock().unwrap().push(command);
                        if reader.get_mut().write_all(answer).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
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

#[tokio::test]
async fn real_resp_auth_inventory_renewal_and_graceful_withdraw() {
    let fake = FakeValkey::start().await;
    let owner = owner_pg::PgTestFixture::start(Owner::Signoz, None).await;
    let port = unused_port();
    let mut process = Process(
        Command::new(env!("CARGO_BIN_EXE_briareus-signoz"))
            .env_clear()
            .envs(owner.envs())
            .env("BRIAREUS_SERVICE_TOKEN", "synthetic-panel-token")
            .env("RUST_MCP_DISCOVERY_ENABLED", "true")
            .env("VALKEY_URL", format!("redis://127.0.0.1:{}/0", fake.port))
            .env("VALKEY_USERNAME", "default")
            .env("VALKEY_PASSWORD", SECRET)
            .env("VALKEY_NAMESPACE", "briareus:v1")
            .env("DEPLOYMENT_ENVIRONMENT", "production")
            .env("PORT", port.to_string())
            .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*")
            .env("OTEL_ENDPOINT", "")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}/health/discovery");
    let deadline = Instant::now() + Duration::from_secs(10);
    let health: Value = loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "SigNoz process exited before discovery readiness"
        );
        if let Ok(response) = client.get(&url).send().await
            && response.status().is_success()
        {
            break response.json().await.unwrap();
        }
        assert!(Instant::now() < deadline, "discovery readiness timed out");
        sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(
        health,
        json!({
            "service": {"id":"signoz", "name":"SigNoz", "group":"observability"},
            "environment":"production", "ready":true
        })
    );
    let calls = fake.calls();
    assert!(calls.iter().any(|c| c == &["AUTH", "default", SECRET]));
    let inventory = calls
        .iter()
        .find(|c| {
            c.first().map(String::as_str) == Some("SET")
                && c.get(1).map(String::as_str) == Some(INVENTORY)
        })
        .expect("inventory registration");
    assert_eq!(
        serde_json::from_str::<Value>(&inventory[2]).unwrap(),
        json!({
            "id":"signoz", "name":"SigNoz", "group":"observability"
        })
    );
    let lease = calls
        .iter()
        .find(|c| {
            c.first().map(String::as_str) == Some("SET")
                && c.get(1).is_some_and(|s| s.starts_with(LEASE_PREFIX))
        })
        .expect("initial service lease");
    let lease_key = lease[1].clone();
    assert_eq!(&lease[2..], ["1", "EX", "20"]);

    let deadline = Instant::now() + Duration::from_secs(9);
    loop {
        if fake
            .calls()
            .iter()
            .filter(|c| {
                c.first().map(String::as_str) == Some("SET") && c.get(1) == Some(&lease_key)
            })
            .count()
            >= 2
        {
            break;
        }
        assert!(Instant::now() < deadline, "service lease was not renewed");
        sleep(Duration::from_millis(50)).await;
    }
    // The Rust Hand must remove its own lease on orderly termination.
    // SAFETY: this PID belongs to the currently running synthetic child.
    let signaled = unsafe { libc::kill(process.0.id() as i32, libc::SIGTERM) };
    assert_eq!(signaled, 0);
    let deadline = Instant::now() + Duration::from_secs(9);
    loop {
        if fake.calls().iter().any(|c| c == &["DEL", &lease_key]) {
            break;
        }
        assert!(Instant::now() < deadline, "service lease was not withdrawn");
        sleep(Duration::from_millis(50)).await;
    }
    let deadline = Instant::now() + Duration::from_secs(6);
    while process.0.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "SigNoz did not exit after SIGTERM"
        );
        sleep(Duration::from_millis(50)).await;
    }
}
