use super::*;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    time::sleep,
};

async fn read_command(stream: &mut BufReader<TcpStream>) -> Option<Vec<String>> {
    let mut line = String::new();
    stream.read_line(&mut line).await.ok()?;
    let count: usize = line.strip_prefix('*')?.trim().parse().ok()?;
    let mut arguments = Vec::new();
    for _ in 0..count {
        arguments.push(read_argument(stream).await?);
    }
    Some(arguments)
}

fn fixture_config(port: u16) -> DiscoveryConfig {
    DiscoveryConfig {
        enabled: true,
        valkey_url: format!("redis://127.0.0.1:{port}/0"),
        username: "default".into(),
        password: "fixture".into(),
        namespace: "briareus:v1".into(),
        environment: "test".into(),
    }
}

fn fixture_registry(port: u16) -> DiscoveryRegistry {
    DiscoveryRegistry::new(
        fixture_config(port),
        &ServiceIdentity::new("github", "GitHub", "svc").unwrap(),
        &"a".repeat(32),
    )
    .unwrap()
    .unwrap()
}

async fn read_argument(stream: &mut BufReader<TcpStream>) -> Option<String> {
    let mut line = String::new();
    stream.read_line(&mut line).await.ok()?;
    let count: usize = line.strip_prefix('$')?.trim().parse().ok()?;
    let mut buf = vec![0; count + 2];
    stream.read_exact(&mut buf).await.ok()?;
    if !buf.ends_with(b"\r\n") {
        return None;
    }
    buf.truncate(count);
    String::from_utf8(buf).ok()
}

async fn authenticated_connection(listener: &tokio::net::TcpListener) -> BufReader<TcpStream> {
    let (socket, _) = listener.accept().await.unwrap();
    let mut socket = BufReader::new(socket);
    assert_eq!(
        read_command(&mut socket).await.unwrap(),
        ["AUTH", "default", "fixture"]
    );
    socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
    socket
}

async fn assert_renewal_commands(stream: &mut BufReader<TcpStream>) {
    let inventory = read_command(stream).await.unwrap();
    assert_eq!(inventory[0], "SET");
    assert!(inventory[1].ends_with("inventory:github"));
    assert_eq!(&inventory[3..], ["EX", "60"]);
    let lease = read_command(stream).await.unwrap();
    assert_eq!(lease[0], "SET");
    assert!(lease[1].contains("lease:github:"));
    assert_eq!(&lease[2..], ["1", "EX", "20"]);
}

async fn assert_lease_withdrawal(stream: &mut BufReader<TcpStream>) {
    let del = read_command(stream).await.unwrap();
    assert_eq!(del[0], "DEL");
    assert!(del[1].contains("lease:github:"));
    stream.get_mut().write_all(b":1\r\n").await.unwrap();
}

async fn serve_reused_registry_connection(listener: tokio::net::TcpListener) {
    let mut socket = authenticated_connection(&listener).await;
    for _ in 0..2 {
        assert_renewal_commands(&mut socket).await;
        socket.get_mut().write_all(b"+OK\r\n+OK\r\n").await.unwrap();
    }
    assert_lease_withdrawal(&mut socket).await;
}

async fn serve_ambiguous_registry_connection(listener: tokio::net::TcpListener) {
    for attempt in 0..2 {
        let mut socket = authenticated_connection(&listener).await;
        assert_renewal_commands(&mut socket).await;
        if attempt == 0 {
            // Incomplete reply is ambiguous; never reuse this RESP stream.
            socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
        } else {
            socket.get_mut().write_all(b"+OK\r\n+OK\r\n").await.unwrap();
            assert_lease_withdrawal(&mut socket).await;
        }
    }
}

async fn send_inventory_scan(stream: &mut BufReader<TcpStream>) {
    let one = "briareus:v1:services:test:lease:github:0123456789abcdef0123456789abcdef";
    let two = "briareus:v1:services:test:lease:gitlab:0123456789abcdef0123456789abcdef";
    let answer = format!(
        "*2\r\n$1\r\n0\r\n*2\r\n${}\r\n{one}\r\n${}\r\n{two}\r\n",
        one.len(),
        two.len()
    );
    stream.get_mut().write_all(answer.as_bytes()).await.unwrap();
    for id in ["github", "gitlab"] {
        let key = format!("briareus:v1:services:test:inventory:{id}");
        assert_eq!(
            read_command(stream).await.unwrap(),
            ["GETRANGE", &key, "0", "8192"]
        );
    }
}

async fn send_inventory_payloads(stream: &mut BufReader<TcpStream>) {
    let first = r#"{"id":"github","name":"GitHub","group":"svc"}"#;
    let second = r#"{"id":"gitlab","name":"GitLab","group":"svc"}"#;
    let answer = format!(
        "${}\r\n{first}\r\n${}\r\n{second}\r\n",
        first.len(),
        second.len()
    );
    stream.get_mut().write_all(answer.as_bytes()).await.unwrap();
}

async fn serve_inventory_connection(listener: tokio::net::TcpListener) {
    let mut socket = authenticated_connection(&listener).await;
    assert_eq!(read_command(&mut socket).await.unwrap()[0], "SCAN");
    send_inventory_scan(&mut socket).await;
    send_inventory_payloads(&mut socket).await;
}

async fn serve_slow_scan_connection(listener: tokio::net::TcpListener) {
    let mut socket = authenticated_connection(&listener).await;
    assert_eq!(read_command(&mut socket).await.unwrap()[0], "SCAN");
    for chunk in [b"*2\r\n".as_slice(), b"$1\r\n0\r\n", b"*0\r\n"] {
        sleep(Duration::from_millis(750)).await;
        if socket.get_mut().write_all(chunk).await.is_err() {
            break;
        }
    }
}

fn scan_fixture_reply(key: &str) -> Vec<u8> {
    format!("*2\r\n$1\r\n0\r\n*1\r\n${}\r\n{}\r\n", key.len(), key).into_bytes()
}

fn is_fixture_auth(op: &str, user: &str, password: &str) -> bool {
    op == "AUTH" && user == "default" && password == "fixture"
}

fn scan_pattern(pattern: &str) -> Vec<u8> {
    if pattern.ends_with("lease:*") {
        scan_fixture_reply(
            "briareus:v1:services:test:lease:github:0123456789abcdef0123456789abcdef",
        )
    } else if pattern.ends_with("inventory:*") {
        scan_fixture_reply("briareus:v1:services:test:inventory:github")
    } else {
        b"-ERROR\r\n".to_vec()
    }
}

fn live_valkey_reply(values: &[String]) -> Vec<u8> {
    match values {
        [op, user, pwd] if is_fixture_auth(op, user, pwd) => b"+OK\r\n".to_vec(),
        [op, _, _, pattern, _, _] if op == "SCAN" => scan_pattern(pattern),
        [op, key, start, end]
            if op == "GETRANGE"
                && start == "0"
                && end == "8192"
                && key.ends_with("inventory:github") =>
        {
            let data = r#"{"id":"github","name":"GitHub","group":"svc"}"#;
            format!("${}\r\n{}\r\n", data.len(), data).into_bytes()
        }
        _ => b"-ERROR\r\n".to_vec(),
    }
}

async fn serve_live_client(socket: TcpStream) {
    let mut stream = BufReader::new(socket);
    while let Some(values) = read_command(&mut stream).await {
        if stream
            .get_mut()
            .write_all(&live_valkey_reply(&values))
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn serve_live_valkey(listener: tokio::net::TcpListener) {
    for _ in 0..4 {
        let (socket, _) = listener.accept().await.unwrap();
        tokio::spawn(serve_live_client(socket));
    }
}

#[test]
fn registry_and_reader_reject_unsafe_valkey_endpoints() {
    let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
    let mut config = fixture_config(6379);
    for url in [
        "rediss://127.0.0.1/0",
        "redis://user@127.0.0.1/0",
        "redis://127.0.0.1/1",
        "redis://127.0.0.1/0?override=1",
        "redis://127.0.0.1/0#fragment",
    ] {
        config.valkey_url = url.to_owned();
        assert!(DiscoveryReader::new(&config).is_err(), "{url}");
        assert!(
            DiscoveryRegistry::new(config.clone(), &identity, &"a".repeat(32)).is_err(),
            "{url}"
        );
    }
}

#[test]
fn reader_preserves_legacy_namespace_length_without_expanding_registration() {
    let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
    let mut config = fixture_config(6379);
    config.namespace = "n".repeat(65);
    assert!(DiscoveryReader::new(&config).is_ok());
    assert!(DiscoveryRegistry::new(config, &identity, &"a".repeat(32)).is_err());
}

#[tokio::test]
async fn registry_pipelines_both_sets_and_reuses_authenticated_socket() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_reused_registry_connection(listener));
    let registry = fixture_registry(port);
    registry.announce().await.unwrap();
    registry.announce().await.unwrap();
    registry.withdraw().await.unwrap();
    timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn failed_registration_discards_socket_and_next_renewal_recovers() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_ambiguous_registry_connection(listener));
    let registry = fixture_registry(port);
    assert!(registry.announce().await.is_err());
    registry.announce().await.unwrap();
    registry.withdraw().await.unwrap();
    timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn inventory_reuses_scan_socket_and_pipelines_reads() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_inventory_connection(listener));
    let reader = DiscoveryReader::new(&fixture_config(port)).unwrap();
    let identities = timeout(Duration::from_secs(4), reader.inventory())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(identities.len(), 2);
    timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn slow_scan_cannot_extend_the_total_snapshot_deadline() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_slow_scan_connection(listener));
    let reader = DiscoveryReader::new(&fixture_config(port)).unwrap();
    let began = tokio::time::Instant::now();
    assert!(
        reader.active_services().await.is_err(),
        "a trickling peer exceeded the snapshot budget"
    );
    assert!(began.elapsed() < Duration::from_millis(2800));
    server.abort();
}

#[tokio::test]
async fn authenticates_and_discovers_live_lease_and_inventory() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_live_valkey(listener));
    let client = DiscoveryReader::new(&fixture_config(port)).unwrap();
    assert_eq!(
        client.active_services().await.unwrap(),
        ["github".to_owned()].into()
    );
    assert_eq!(
        client.inventory().await.unwrap(),
        vec![ServiceIdentity::new("github", "GitHub", "svc").unwrap()]
    );
    server.abort();
}

#[test]
fn malformed_single_entry_cannot_hide_or_impersonate_other_hands() {
    let payload = r#"{"id":"sample","name":"Sample","group":"svc"}"#;
    assert!(inventory_identity("i:sample", "i:", payload).is_some());
    assert!(inventory_identity("i:github", "i:", payload).is_none());
    assert!(inventory_identity("i:broken", "i:", "{").is_none());
    assert!(inventory_identity("i:sample", "i:", &payload.replace("svc", "admin")).is_none());
}
