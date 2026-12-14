//! ZITADEL API application key and RFC 7523 client assertion. The issuer, not
//! this verifier, issues access tokens. Never serialize or format the key.
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::Deserialize;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::TokenError;

const MAX_KEY_JSON_BYTES: usize = 32_768;
const LIFETIME_SECONDS: u64 = 60;
pub(super) const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
const INVALID_KEY: TokenError = TokenError {
    reason: "invalid_machine_credential",
};
const SIGNING_FAILED: TokenError = TokenError {
    reason: "provider_unavailable",
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplicationKey {
    #[serde(rename = "type")]
    kind: String,
    client_id: String,
    key_id: String,
    key: String,
    app_id: String,
}

/// Validated, purpose-specific key. Distinct from the browser client and the
/// resource audience; no client-secret or pre-signed assertion fallback.
pub struct MachineCredential {
    client_id: String,
    key_id: String,
    key: EncodingKey,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id.trim() == id
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

impl ApplicationKey {
    fn validate(&self) -> Result<(), TokenError> {
        if self.kind != "application"
            || !valid_id(&self.client_id)
            || !valid_id(&self.key_id)
            || !valid_id(&self.app_id)
        {
            return Err(INVALID_KEY);
        }
        Ok(())
    }

    fn rsa_private_key_der(&self) -> Result<Vec<u8>, TokenError> {
        // Accept precisely one PKCS#1 RSA PEM, matching the RDC export.
        let pem = self.key.trim();
        let encoded = pem
            .strip_prefix("-----BEGIN RSA PRIVATE KEY-----")
            .and_then(|value| value.strip_suffix("-----END RSA PRIVATE KEY-----"))
            .ok_or(INVALID_KEY)?;
        STANDARD
            .decode(encoded.split_ascii_whitespace().collect::<String>())
            .map_err(|_| INVALID_KEY)
    }
}

impl MachineCredential {
    pub fn from_application_json(raw: &str, issuer: &str) -> Result<Self, TokenError> {
        if raw.is_empty() || raw.len() > MAX_KEY_JSON_BYTES {
            return Err(INVALID_KEY);
        }
        let document: ApplicationKey = serde_json::from_str(raw).map_err(|_| INVALID_KEY)?;
        document.validate()?;
        let der = document.rsa_private_key_der()?;
        let credential = Self {
            client_id: document.client_id,
            key_id: document.key_id,
            key: EncodingKey::from_rsa_der(&der),
        };
        // Constructing an EncodingKey alone does not validate private key bytes.
        credential.assertion(issuer).map_err(|_| INVALID_KEY)?;
        Ok(credential)
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub(super) fn assertion(&self, issuer: &str) -> Result<String, TokenError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| SIGNING_FAILED)?
            .as_secs();
        let mut random = [0u8; 16];
        aws_lc_rs::rand::fill(&mut random).map_err(|_| SIGNING_FAILED)?;
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.key_id.clone());
        let claims = serde_json::json!({"iss": self.client_id,"sub": self.client_id,"aud": issuer,"iat":now,"exp":now.checked_add(LIFETIME_SECONDS).ok_or(SIGNING_FAILED)?,"jti":URL_SAFE_NO_PAD.encode(random)});
        encode(&header, &claims, &self.key).map_err(|_| SIGNING_FAILED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_or_non_application_keys_fail_without_echoing_input() {
        for raw in [
            "",
            "not json",
            r#"{"type":"serviceaccount","clientId":"client","keyId":"key","appId":"app","key":"secret"}"#,
            r#"{"type":"application","clientId":"client","keyId":"key","appId":"app","key":"-----BEGIN RSA PRIVATE KEY-----\nYQ==\n-----END RSA PRIVATE KEY-----"}"#,
        ] {
            assert_eq!(
                MachineCredential::from_application_json(raw, "https://issuer.example").err(),
                Some(INVALID_KEY)
            );
        }
    }
}
