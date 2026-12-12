//! Credential-free, bounded downloads of provider-issued HTTPS redirects.
//! DNS is resolved once per hop, checked, and pinned for the TLS connection.
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use reqwest::{Client, Response, Url};
use url::Host;

use crate::HandError;

pub(crate) const MAX_DOWNLOAD_BYTES: usize = 16 * 1024 * 1024;

pub(crate) async fn bounded_bytes(
    mut response: Response,
    max_bytes: usize,
) -> Result<Vec<u8>, HandError> {
    if !(1..=MAX_DOWNLOAD_BYTES).contains(&max_bytes) {
        return Err(HandError::Invalid("invalid download size limit".into()));
    }
    if response
        .content_length()
        .is_some_and(|size| size > max_bytes as u64)
    {
        return Err(HandError::InvalidResponse);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| HandError::Transport)? {
        if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
            return Err(HandError::InvalidResponse);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

pub(crate) fn location(response: &Response) -> Result<Url, HandError> {
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or(HandError::InvalidResponse)?;
    response
        .url()
        .join(location)
        .map_err(|_| HandError::InvalidResponse)
}

fn reserved_ipv4_octets([a, b, c, _]: [u8; 4]) -> bool {
    a == 0
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && matches!(b, 18 | 19))
}

fn public_ipv4(ip: std::net::Ipv4Addr) -> bool {
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || ip.is_broadcast()
        || ip.is_multicast()
        || reserved_ipv4_octets(ip.octets()))
}

fn public_ipv6(ip: std::net::Ipv6Addr) -> bool {
    let [a, b, ..] = ip.segments();
    // Require allocated global unicast; reject documentation and transition space.
    (a & 0xe000) == 0x2000
        && !(a == 0x2001 && (b < 0x0200 || b == 0x0db8))
        && a != 0x2002
        && !(a == 0x3fff && b < 0x1000)
}

/// Reject special-use IP addresses even when DNS mixes public and private results.
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_ipv4(ip),
        IpAddr::V6(ip) => public_ipv6(ip),
    }
}

fn https_host(url: &Url) -> Result<Host<&str>, HandError> {
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(HandError::Forbidden);
    }
    url.host().ok_or(HandError::Forbidden)
}

async fn checked_address(url: &Url) -> Result<SocketAddr, HandError> {
    let addresses: Vec<_> = match https_host(url)? {
        Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), 443)],
        Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), 443)],
        Host::Domain(host) => {
            tokio::time::timeout(Duration::from_secs(8), tokio::net::lookup_host((host, 443)))
                .await
                .map_err(|_| HandError::Transport)?
                .map_err(|_| HandError::Transport)?
                .collect()
        }
    };
    if addresses.is_empty() || addresses.iter().any(|addr| !public_ip(addr.ip())) {
        return Err(HandError::Forbidden);
    }
    addresses
        .into_iter()
        .min_by_key(|addr| (addr.is_ipv6(), addr.ip()))
        .ok_or(HandError::Forbidden)
}

fn pinned_public_https_client(url: &Url, address: SocketAddr) -> Result<Client, HandError> {
    let mut builder = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .user_agent("briareus");
    if let Host::Domain(host) = https_host(url)? {
        builder = builder.resolve(host, address);
    }
    builder.build().map_err(|_| HandError::Configuration)
}

async fn get_public_https(url: &Url) -> Result<Response, HandError> {
    let address = checked_address(url).await?;
    pinned_public_https_client(url, address)?
        .get(url.clone())
        .send()
        .await
        .map_err(|_| HandError::Transport)
}

pub(crate) async fn public_https(mut url: Url, max_bytes: usize) -> Result<Vec<u8>, HandError> {
    // At most three redirects after the initial public request; never forward credentials.
    for _ in 0..=3 {
        let response = get_public_https(&url).await?;
        let status = response.status().as_u16();
        if status == 200 {
            return bounded_bytes(response, max_bytes).await;
        }
        if !redirect(status) {
            return Err(HandError::UpstreamStatus(status));
        }
        url = location(&response)?;
    }
    Err(HandError::InvalidResponse)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_transition_and_reserved_ipv6_ranges() {
        for value in [
            "::1",
            "::ffff:8.8.8.8",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "2002::1",
            "3fff::1",
        ] {
            assert!(!public_ip(value.parse().unwrap()), "{value}");
        }
    }

    #[test]
    fn accepts_global_unicast_only() {
        for value in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public_ip(value.parse().unwrap()), "{value}");
        }
    }

    #[test]
    fn public_unicast_excludes_private_reserved_and_transition_addresses() {
        for value in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "100.64.1.1",
            "192.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "0.1.2.3",
        ] {
            assert!(!public_ip(value.parse().unwrap()), "{value}");
        }
    }

    #[tokio::test]
    async fn private_redirect_is_rejected_before_connection() {
        for url in [
            "http://8.8.8.8/a",
            "https://127.0.0.1/a",
            "https://[::1]/a",
            "https://user:password@8.8.8.8/a",
            "https://8.8.8.8:444/a",
        ] {
            assert!(
                checked_address(&Url::parse(url).unwrap()).await.is_err(),
                "{url}"
            );
        }
    }
}
