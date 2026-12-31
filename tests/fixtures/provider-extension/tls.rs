//! Ephemeral signing material and HTTPS fixture. Never reads a node key.
use std::{process::Command, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer},
    },
};

fn openssl(root: &std::path::Path, args: &[&str]) {
    let result = Command::new("openssl")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "openssl fixture generation failed");
}

const CA: &[&str] = &[
    "req",
    "-new",
    "-newkey",
    "ec",
    "-pkeyopt",
    "ec_paramgen_curve:prime256v1",
    "-x509",
    "-days",
    "1",
    "-nodes",
    "-subj",
    "/CN=fixture",
    "-keyout",
    "ca.key",
    "-out",
    "ca.pem",
];
const LEAF: &[&str] = &[
    "req",
    "-new",
    "-newkey",
    "ec",
    "-pkeyopt",
    "ec_paramgen_curve:prime256v1",
    "-nodes",
    "-subj",
    "/CN=loopback",
    "-keyout",
    "key.pem",
    "-out",
    "leaf.csr",
];
const SIGN: &[&str] = &[
    "x509",
    "-req",
    "-days",
    "1",
    "-in",
    "leaf.csr",
    "-CA",
    "ca.pem",
    "-CAkey",
    "ca.key",
    "-CAcreateserial",
    "-extfile",
    "ext",
    "-outform",
    "DER",
    "-out",
    "leaf.der",
];
const KEY: &[&str] = &[
    "pkcs8", "-topk8", "-nocrypt", "-in", "key.pem", "-outform", "DER", "-out", "key.der",
];

fn generate(root: &std::path::Path) {
    openssl(root, CA);
    openssl(root, LEAF);
    std::fs::write(
        root.join("ext"),
        "subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\n",
    )
    .unwrap();
    openssl(root, SIGN);
    openssl(root, KEY);
}

fn certificate() -> (TlsAcceptor, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    generate(root);
    let ca = std::fs::read_to_string(root.join("ca.pem")).unwrap();
    let cert = CertificateDer::from(std::fs::read(root.join("leaf.der")).unwrap());
    let key = PrivateKeyDer::try_from(std::fs::read(root.join("key.der")).unwrap()).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    (TlsAcceptor::from(Arc::new(config)), ca)
}

fn reply(request: &str) -> String {
    let valid = request.starts_with("GET /tenant HTTP/1.1")
        && request
            .lines()
            .any(|line| line.eq_ignore_ascii_case("X-Cloud-Key: disposable-provider-secret"));
    let status = if valid { "200 OK" } else { "401 Unauthorized" };
    let data = r#"{"tenant":"tenant-1","region":"test","secret":"disposable-provider-secret"}"#;
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{data}",
        data.len()
    )
}

async fn serve(listener: TcpListener, tls: TlsAcceptor) {
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let mut channel = tls.accept(stream).await.unwrap();
        let mut data = Vec::new();
        while data.len() < 8192 && !data.ends_with(b"\r\n\r\n") {
            data.push(channel.read_u8().await.unwrap());
        }
        let answer = reply(std::str::from_utf8(&data).unwrap());
        channel.write_all(answer.as_bytes()).await.unwrap();
        channel.shutdown().await.unwrap();
    }
}

pub(super) async fn start() -> (String, String, tokio::task::JoinHandle<()>) {
    let (tls, ca) = certificate();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    (url, ca, tokio::spawn(serve(listener, tls)))
}
