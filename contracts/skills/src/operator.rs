//! Verified operator identity transmitted only across authenticated private administration.
use sha2::{Digest, Sha256};

pub const SKILLS_OPERATOR_HEADER: &str = "x-briareus-skill-operator";
pub fn principal_key(subject: &str, client_id: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"briareus/v1/skills-manager/principal/v1\0");
    for value in [subject, client_id] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    format!("{:x}", hash.finalize())
}
pub fn valid_principal_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
