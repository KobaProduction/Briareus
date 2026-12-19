use super::super::super::chromium_plan::Site;
use super::super::owner::OwnerKeys;
use super::{
    Provisioned,
    transport::Port,
    wire::{OBSERVER, PUBLISHER},
};
use anyhow::{Result, bail, ensure};
use jsonwebtoken::{DecodingKey, EncodingKey};
use serde::Deserialize;
use std::{path::Path, sync::Arc};
use tokio::net::UnixListener;
use zeroize::Zeroizing;

mod socket;
use socket::OwnedSocket;
const CONFIG: &str = "/etc/briareus-resource-controller";
const SOCKET: &str = "/run/briareus-resource-controller/control.sock";
const WRITER: &str = "/run/briareus-resource-publisher/publish.sock";
const OBSERVER_SOCKET: &str = "/run/briareus-resource-observer/observe.sock";

#[derive(Clone)]
pub(super) struct Config {
    pub(super) node: String,
    site: Site,
    pub(super) approved_shape: [u8; 32],
}
impl Config {
    pub(super) fn site(&self) -> Site {
        self.site
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    node: String,
    site: String,
    approved_shape: String,
}

pub(super) struct Active {
    pub(super) inbound: OwnerKeys,
    pub(super) authority: Provisioned,
    pub(super) listener: UnixListener,
    pub(super) socket: OwnedSocket,
}

pub(super) fn active() -> Result<Option<Active>> {
    match std::env::var("BRIAREUS_CHROMIUM_CONTROLLER_ENABLED").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("0") => Ok(None),
        Ok("1") => configured(Path::new(CONFIG)).map(Some),
        _ => bail!("invalid controller enable flag"),
    }
}

fn configured(path: &Path) -> Result<Active> {
    let cfg = parse(&read(path, "scope.json")?)?;
    let issuer = load_keys(path)?;
    let owner_sign = Arc::new(issuer.owner_sign);
    let publisher = Port::new(Path::new(WRITER), PUBLISHER, issuer.publisher)?;
    let observer = Port::new(Path::new(OBSERVER_SOCKET), OBSERVER, issuer.observer)?;
    let (listener, socket) = OwnedSocket::bind(Path::new(SOCKET))?;
    Ok(Active {
        inbound: issuer.inbound,
        authority: Provisioned {
            cfg,
            owner_sign,
            publisher,
            observer,
        },
        listener,
        socket,
    })
}

fn parse(blob: &str) -> Result<Config> {
    let data: Settings =
        serde_json::from_str(blob).map_err(|_| anyhow::anyhow!("invalid controller scope"))?;
    let site = match data.site.as_str() {
        "tambov" => Site::Tambov,
        "morshansk" => Site::Morshansk,
        _ => bail!("unknown Chromium site"),
    };
    ensure!(
        !data.node.trim().is_empty()
            && data.node.len() <= 200
            && !data.node.chars().any(char::is_control),
        "invalid bound Gateway node"
    );
    Ok(Config {
        node: data.node,
        site,
        approved_shape: parse_digest(&data.approved_shape)?,
    })
}

fn parse_digest(digest: &str) -> Result<[u8; 32]> {
    ensure!(
        digest.len() == 64 && digest.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')),
        "invalid reviewed Compose shape"
    );
    let mut bytes = [0; 32];
    for (i, out) in bytes.iter_mut().enumerate() {
        *out = u8::from_str_radix(&digest[i * 2..i * 2 + 2], 16)?;
    }
    ensure!(bytes != [0; 32], "empty reviewed Compose shape");
    Ok(bytes)
}

struct Keys {
    inbound: OwnerKeys,
    owner_sign: EncodingKey,
    publisher: DecodingKey,
    observer: DecodingKey,
}
fn load_keys(path: &Path) -> Result<Keys> {
    let panel = read(path, "panel-verify.pem")?;
    let publisher = read(path, "publisher-verify.pem")?;
    let observer = read(path, "observer-verify.pem")?;
    distinct(&[&panel, &publisher, &observer])?;
    let owner = read(path, "owner-sign.pem")?;
    let reply = read(path, "panel-reply-sign.pem")?;
    distinct(&[&owner, &reply])?;
    Ok(Keys {
        inbound: OwnerKeys {
            panel_verify: verify_key(&panel)?,
            controller_sign: sign_key(&reply)?,
        },
        owner_sign: sign_key(&owner)?,
        publisher: verify_key(&publisher)?,
        observer: verify_key(&observer)?,
    })
}

fn sign_key(text: &str) -> Result<EncodingKey> {
    EncodingKey::from_ed_pem(text.as_bytes())
        .map_err(|_| anyhow::anyhow!("invalid controller signing key"))
}
fn verify_key(text: &str) -> Result<DecodingKey> {
    DecodingKey::from_ed_pem(text.as_bytes())
        .map_err(|_| anyhow::anyhow!("invalid controller verification key"))
}
fn distinct(keys: &[&str]) -> Result<()> {
    let normalized = keys
        .iter()
        .map(|k| key_fingerprint(k))
        .collect::<std::collections::BTreeSet<_>>();
    ensure!(
        normalized.len() == keys.len(),
        "controller key roles must be independent"
    );
    Ok(())
}
fn key_fingerprint(key: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for word in key.split_whitespace() {
        digest.update(word.as_bytes());
    }
    digest.finalize().into()
}
fn read(directory: &Path, file: &str) -> Result<Zeroizing<String>> {
    use rustix::fs::{Mode, OFlags, open};
    use std::io::Read;
    let fd = open(
        directory.join(file),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| anyhow::anyhow!("controller scope/key file unavailable"))?;
    let input = std::fs::File::from(fd);
    ensure!(
        input.metadata()?.is_file(),
        "controller scope/key must be a regular file"
    );
    let mut data = Zeroizing::new(String::new());
    input.take(8193).read_to_string(&mut data)?;
    ensure!(data.len() <= 8192, "controller scope/key file is too large");
    Ok(data)
}

#[cfg(test)]
pub(super) fn fixture(node: &str, site: Site, approved_shape: [u8; 32]) -> Config {
    Config {
        node: node.into(),
        site,
        approved_shape,
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;
    #[test]
    fn settings_reject_unknown_selectors_and_never_follow_key_links() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("regular.pem"), "fixture").unwrap();
        std::os::unix::fs::symlink("regular.pem", dir.path().join("linked.pem")).unwrap();
        assert!(read(dir.path(), "linked.pem").is_err());
        assert_eq!(&**read(dir.path(), "regular.pem").unwrap(), "fixture");
        let bad = serde_json::json!({"node":"a","site":"tambov","approved_shape":"a".repeat(64),"host":"production"});
        assert!(parse(&bad.to_string()).is_err());
    }
}
