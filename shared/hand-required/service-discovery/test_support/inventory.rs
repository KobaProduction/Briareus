use super::*;

async fn replies(payload: Vec<u8>) -> BufReader<TcpStream> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (mut writer, _) = listener.accept().await.unwrap();
    tokio::spawn(async move { writer.write_all(&payload).await.unwrap() });
    BufReader::new(socket)
}

fn bulk(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(format!("${}\r\n", value.len()).as_bytes());
    out.extend_from_slice(value);
    out.extend_from_slice(b"\r\n");
}

#[tokio::test]
async fn bad_records_do_not_erase_a_healthy_neighbour() {
    let mut payload =
        b"-WRONGTYPE Operation against a key holding the wrong kind of value\r\n".to_vec();
    bulk(&mut payload, &[0xff]);
    bulk(&mut payload, &vec![b'x'; 8193]);
    bulk(&mut payload, b"");
    bulk(&mut payload, br#"{"id":"ok","name":"Good","group":"svc"}"#);
    let keys = ["wrongtype", "utf8", "size", "empty", "ok"].map(|s| format!("i:{s}"));
    let mut stream = replies(payload).await;
    let result = DiscoveryReader::collect_inventory_batch(&mut stream, &keys, "i:")
        .await
        .unwrap();
    assert_eq!(result, [ServiceIdentity::new("ok", "Good", "svc").unwrap()]);
}

#[tokio::test]
async fn protocol_and_auth_errors_in_inventory_still_deny_access() {
    for payload in [
        b"-NOPERM denied\r\n".as_slice(),
        b"$3\r\nabc?\n",
        b"$3\r\nx",
    ] {
        let mut stream = replies(payload.to_vec()).await;
        assert!(DiscoveryReader::inventory_bulk(&mut stream).await.is_err());
    }
}

#[test]
fn registry_validates_even_deserialized_identities() {
    let mut identity = ServiceIdentity::new("example", "Sample", "svc").unwrap();
    let cfg = DiscoveryConfig {
        enabled: true,
        valkey_url: "redis://127.0.0.1:1/0".into(),
        username: "default".into(),
        password: "fixture".into(),
        namespace: "test".into(),
        environment: "test".into(),
    };
    identity.name = "x".repeat(9000);
    assert!(DiscoveryRegistry::new(cfg.clone(), &identity, &"a".repeat(32)).is_err());
    identity.name = "Good".into();
    identity.group = "internal".into();
    assert!(DiscoveryRegistry::new(cfg, &identity, &"a".repeat(32)).is_err());
    assert!(ServiceIdentity::new("example", "Good", "internal").is_err());
}
