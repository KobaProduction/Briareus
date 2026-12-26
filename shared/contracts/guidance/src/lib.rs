//! Short-lived, audience-bound identity for an opted-in Hand. No OAuth token
//! or raw user identifier is sent to the Hand. Construct only after admission.
#[cfg(feature = "mcp")]
pub mod help;
pub mod budget;
pub mod instructions;
#[cfg(feature = "admin")]
pub mod admin;
#[cfg(feature = "postgres")]
pub mod storage;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HEADER: &str = "x-briareus-guidance-actor";
type Signer = Hmac<Sha256>;

#[derive(Clone)]
pub struct Authority(Signer);

#[derive(Clone)]
pub struct Actor {
    pub key: String,
}

fn now() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

pub fn owner_key(subject: &str) -> String {
    hex::encode(Sha256::digest(subject.as_bytes()))
}

impl Authority {
    pub fn new(secret: &str, environment: &str, audience: &str) -> Option<Self> {
        if secret.trim().is_empty() || environment.is_empty() || audience.is_empty() {
            return None;
        }
        let mut signer = Signer::new_from_slice(secret.as_bytes()).ok()?;
        signer.update(b"briareus/guidance/v1\0");
        for field in [environment, audience] {
            signer.update(&(field.len() as u64).to_be_bytes());
            signer.update(field.as_bytes());
        }
        Some(Self(signer))
    }

    pub fn issue(&self, subject: &str, expires: u64) -> Option<String> {
        let issued = now()?;
        if subject.trim().is_empty() || expires <= issued {
            return None;
        }
        // Keep preferences across token rotations and different clients of one issuer.
        let key = owner_key(subject);
        let body = format!("{}.{key}", expires.min(issued + 30));
        let mut mac = self.0.clone();
        mac.update(body.as_bytes());
        Some(format!(
            "{body}.{}",
            hex::encode(mac.finalize().into_bytes())
        ))
    }

    pub fn verify(&self, proof: &str) -> Option<Actor> {
        if proof.len() > 160 {
            return None;
        }
        let (body, tag) = proof.rsplit_once('.')?;
        let mut mac = self.0.clone();
        mac.update(body.as_bytes());
        mac.verify_slice(&hex::decode(tag).ok()?).ok()?;
        let mut parts = body.split('.');
        let expires = parts.next()?.parse::<u64>().ok()?;
        let instant = now()?;
        if expires <= instant || expires > instant + 30 {
            return None;
        }
        let key = parts.next()?.to_owned();
        if key.len() != 64 || parts.next().is_some() {
            return None;
        }
        Some(Actor { key })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audience_environment_integrity_and_expiry_are_checked() {
        let signer = Authority::new("fixture", "test", "hand").unwrap();
        let proof = signer.issue("alice", u64::MAX).unwrap();
        assert!(signer.verify(&proof).is_some());
        assert!(signer.verify(&proof.replacen(".", ".0", 1)).is_none());
        for (env, hand) in [("test", "other"), ("prod", "hand")] {
            assert!(
                Authority::new("fixture", env, hand)
                    .unwrap()
                    .verify(&proof)
                    .is_none()
            );
        }
        assert!(signer.issue("alice", 0).is_none());
        assert!(signer.issue("", u64::MAX).is_none());
    }
}
