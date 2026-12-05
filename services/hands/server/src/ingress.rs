//! Streaming attachment ingestion. Each HTTPS hop is independently validated
//! and DNS-pinned before connecting; credentials and proxy env are not used.
use crate::workspace::{FileError, Workspace};
use briareus_hand_core::is_public_unicast;
use reqwest::{Client, Response, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io::Write, net::SocketAddr, time::Duration};
use url::Host;

#[derive(Debug, thiserror::Error)]
pub enum IngressError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("attachment download failed")]
    Transport,
    #[error(transparent)]
    File(#[from] FileError),
    #[error("attachment storage failed")]
    Io(#[from] std::io::Error),
}
type Result<T> = std::result::Result<T, IngressError>;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientFile {
    pub download_url: String,
    pub file_id: Option<String>,
    pub mime_type: Option<String>,
    pub file_name: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestRequest {
    pub file: ClientFile,
    pub destination: String,
    #[serde(default)]
    pub expected_size: Option<u64>,
    #[serde(default)]
    pub expected_sha256: String,
    #[serde(default)]
    pub overwrite: bool,
}
fn digest(value: &str) -> Result<String> {
    let digest = value.trim().to_ascii_lowercase();
    if !digest.is_empty() && (digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(IngressError::Invalid(
            "expected_sha256 must be a 64-character hex digest",
        ));
    }
    Ok(digest)
}
async fn addresses(url: &Url) -> Result<SocketAddr> {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(IngressError::Invalid(
            "file must resolve to a credential-free HTTPS attachment URL",
        ));
    }
    let port = url
        .port_or_known_default()
        .ok_or(IngressError::Invalid("attachment URL has no port"))?;
    let addresses: Vec<_> = match url
        .host()
        .ok_or(IngressError::Invalid("attachment URL has no hostname"))?
    {
        Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
        Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
        Host::Domain(host) => tokio::time::timeout(
            Duration::from_secs(8),
            tokio::net::lookup_host((host, port)),
        )
        .await
        .map_err(|_| IngressError::Transport)?
        .map_err(|_| IngressError::Transport)?
        .collect(),
    };
    if addresses.is_empty() || addresses.iter().any(|a| !is_public_unicast(a.ip())) {
        return Err(IngressError::Invalid(
            "attachment URL resolves to a non-public address",
        ));
    }
    addresses
        .into_iter()
        .min_by_key(|a| (a.is_ipv6(), a.ip()))
        .ok_or(IngressError::Transport)
}
async fn open(url: Url) -> Result<Response> {
    open_with(
        url,
        |url| async move { addresses(&url).await },
        |builder| builder,
    )
    .await
}
// The resolver and trust configuration are injected only by local tests.
// Production always uses the public-address validator and normal TLS roots.
async fn open_with<F, Fut, C>(mut url: Url, resolve: F, configure: C) -> Result<Response>
where
    F: Fn(Url) -> Fut,
    Fut: std::future::Future<Output = Result<SocketAddr>>,
    C: Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
{
    for _ in 0..=10 {
        let address = resolve(url.clone()).await?;
        let mut builder = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent("briareus/0.1 workspace-ingress");
        if let Some(Host::Domain(host)) = url.host() {
            builder = builder.resolve(host, address);
        }
        let response = configure(builder)
            .build()
            .map_err(|_| IngressError::Transport)?
            .get(url)
            .send()
            .await
            .map_err(|_| IngressError::Transport)?;
        if response.status().is_success() {
            return Ok(response);
        }
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err(IngressError::Transport);
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(IngressError::Transport)?;
        url = response
            .url()
            .join(location)
            .map_err(|_| IngressError::Transport)?;
    }
    Err(IngressError::Transport)
}
fn declared_size(declared: Option<u64>, expected: Option<u64>, limit: u64) -> Result<()> {
    if declared.is_some_and(|size| size > limit) {
        return Err(IngressError::Invalid(
            "attachment exceeds the configured upload size limit",
        ));
    }
    if declared.zip(expected).is_some_and(|(a, b)| a != b) {
        return Err(IngressError::Invalid(
            "attachment Content-Length does not match expected_size",
        ));
    }
    Ok(())
}
pub async fn ingest(workspace: &Workspace, request: IngestRequest, limit: u64) -> Result<Value> {
    let expected = digest(&request.expected_sha256)?;
    if request.expected_size.is_some_and(|s| s > limit) {
        return Err(IngressError::Invalid(
            "expected_size exceeds configured limit",
        ));
    }
    let url = Url::parse(request.file.download_url.trim())
        .map_err(|_| IngressError::Invalid("invalid attachment URL"))?;
    let response = open(url).await?;
    ingest_response(workspace, request, limit, &expected, response).await
}
async fn ingest_response(
    workspace: &Workspace,
    request: IngestRequest,
    limit: u64,
    expected: &str,
    mut response: Response,
) -> Result<Value> {
    declared_size(response.content_length(), request.expected_size, limit)?;
    let (target, mut temporary) =
        workspace.stage_attachment(&request.destination, request.overwrite)?;
    let mut writer = Receipt::new(limit);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| IngressError::Transport)?
    {
        writer.write(&mut temporary, &chunk)?;
    }
    let hash = writer.validate(request.expected_size, expected)?;
    temporary.flush()?;
    let mut result = workspace.publish_attachment(
        &request.destination,
        &target,
        temporary,
        request.overwrite,
    )?;
    result["sha256"] = json!(hash);
    result["completed"] = json!(true);
    result["transport"] = json!("client-file");
    Ok(result)
}
struct Receipt {
    digest: Sha256,
    total: u64,
    limit: u64,
}
impl Receipt {
    fn new(limit: u64) -> Self {
        Self {
            digest: Sha256::new(),
            total: 0,
            limit,
        }
    }
    fn write(&mut self, mut output: impl Write, bytes: &[u8]) -> Result<()> {
        self.total = self
            .total
            .checked_add(bytes.len() as u64)
            .filter(|n| *n <= self.limit)
            .ok_or(IngressError::Invalid(
                "attachment exceeds the configured upload size limit",
            ))?;
        output.write_all(bytes)?;
        self.digest.update(bytes);
        Ok(())
    }
    fn validate(self, expected: Option<u64>, hash: &str) -> Result<String> {
        if expected.is_some_and(|size| size != self.total) {
            return Err(IngressError::Invalid("attachment size mismatch"));
        }
        let actual = format!("{:x}", self.digest.finalize());
        if !hash.is_empty() && hash != actual {
            return Err(IngressError::Invalid("attachment SHA-256 mismatch"));
        }
        Ok(actual)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn private_and_non_https_rejected() {
        for url in [
            "http://8.8.8.8",
            "https://127.0.0.1",
            "https://[::1]",
            "https://169.254.169.254",
            "https://user:pass@8.8.8.8",
        ] {
            assert!(addresses(&Url::parse(url).unwrap()).await.is_err(), "{url}");
        }
    }
    #[tokio::test]
    async fn tls_stream_redirect_integrity_and_atomic_publication() {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::{
            TlsAcceptor,
            rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
        };
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["attachment.fixture.test".into()]).unwrap();
        let trust = reqwest::Certificate::from_der(cert.der()).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        )
        .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let mut stream = acceptor.accept(stream).await.unwrap();
                    let mut header = Vec::new();
                    while !header.ends_with(b"\r\n\r\n") && header.len() < 4096 {
                        header.push(stream.read_u8().await.unwrap());
                    }
                    let request = String::from_utf8_lossy(&header);
                    let response = if request.starts_with("GET /redirect ") {
                        b"HTTP/1.1 302 Found\r\nLocation: /payload\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice()
                    } else if request.starts_with("GET /blocked ") {
                        b"HTTP/1.1 302 Found\r\nLocation: https://127.0.0.1/private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice()
                    } else {
                        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n".as_slice()
                    };
                    stream.write_all(response).await.unwrap();
                    stream.shutdown().await.unwrap();
                });
            }
        });
        let fetch = |path: &str| {
            let url = Url::parse(&format!(
                "https://attachment.fixture.test:{}/{path}",
                address.port()
            ))
            .unwrap();
            let trust = trust.clone();
            async move {
                open_with(
                    url,
                    move |url| async move {
                        // Only the isolated fixture hostname is mapped. Every
                        // other redirect still uses the real SSRF validation.
                        if url.host_str() == Some("attachment.fixture.test")
                            && url.port() == Some(address.port())
                        {
                            Ok(address)
                        } else {
                            addresses(&url).await
                        }
                    },
                    move |builder| builder.add_root_certificate(trust.clone()),
                )
                .await
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(&dir.path().join("workspace")).unwrap();
        let request = |size: Option<u64>, hash: &str, overwrite: bool| IngestRequest {
            file: ClientFile {
                download_url: "fixture".into(),
                file_id: None,
                mime_type: None,
                file_name: None,
            },
            destination: "download.bin".into(),
            expected_size: size,
            expected_sha256: hash.into(),
            overwrite,
        };
        let hash = format!("{:x}", Sha256::digest(b"abcdef"));
        let response = fetch("redirect").await.unwrap();
        let result = ingest_response(
            &workspace,
            request(Some(6), &hash, false),
            10,
            &hash,
            response,
        )
        .await
        .unwrap();
        assert_eq!(result["completed"], true);
        assert_eq!(result["sha256"], hash);
        assert_eq!(
            std::fs::read(workspace.root().join("download.bin")).unwrap(),
            b"abcdef"
        );
        for (limit, size, digest) in [
            (5, None, hash.clone()),
            (10, Some(7), hash.clone()),
            (10, Some(6), "0".repeat(64)),
        ] {
            let response = fetch("payload").await.unwrap();
            assert!(
                ingest_response(
                    &workspace,
                    request(size, &digest, true),
                    limit,
                    &digest,
                    response
                )
                .await
                .is_err()
            );
            assert_eq!(
                std::fs::read(workspace.root().join("download.bin")).unwrap(),
                b"abcdef"
            );
            assert_eq!(std::fs::read_dir(workspace.root()).unwrap().count(), 1);
        }
        assert!(fetch("blocked").await.is_err());
        server.abort();
    }
    #[test]
    fn integrity_failure_does_not_replace_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(&dir.path().join("workspace")).unwrap();
        workspace
            .write_text("data", "original", false, true)
            .unwrap();
        let (target, mut tmp) = workspace.stage_attachment("data", true).unwrap();
        let mut receipt = Receipt::new(4);
        receipt.write(&mut tmp, b"abcd").unwrap();
        assert!(receipt.write(&mut tmp, b"e").is_err());
        drop(tmp);
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        let (target, mut tmp) = workspace.stage_attachment("data", true).unwrap();
        let mut receipt = Receipt::new(10);
        receipt.write(&mut tmp, b"new").unwrap();
        assert!(receipt.validate(Some(3), &"0".repeat(64)).is_err());
        drop(tmp);
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        let (target, mut tmp) = workspace.stage_attachment("data", true).unwrap();
        let mut receipt = Receipt::new(10);
        receipt.write(&mut tmp, b"new").unwrap();
        assert_eq!(
            receipt
                .validate(Some(3), &format!("{:x}", Sha256::digest(b"new")))
                .unwrap(),
            format!("{:x}", Sha256::digest(b"new"))
        );
        workspace
            .publish_attachment("data", &target, tmp, true)
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(workspace.root()).unwrap().count(), 1);
    }
}
