//! Dedicated direction-specific EdDSA keys. Never use Gateway or Git credentials.
use super::wire::{Binding, Envelope};
use crate::admin::ApiError;
use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Serialize, de::DeserializeOwned};

const LIFETIME: u64 = 35;

pub(super) fn seal<T: Serialize>(
    key: &EncodingKey,
    iss: &str,
    aud: &str,
    binding: Binding,
    data: T,
) -> Result<String, ApiError> {
    let claims = Envelope {
        iss: iss.into(),
        aud: aud.into(),
        exp: now().saturating_add(LIFETIME),
        binding,
        data,
    };
    encode(&Header::new(Algorithm::EdDSA), &claims, key).map_err(|_| ApiError::unavailable())
}

pub(super) fn verify<T: DeserializeOwned>(
    key: &DecodingKey,
    iss: &str,
    aud: &str,
    token: &str,
) -> Result<Envelope<T>, ApiError> {
    let mut policy = Validation::new(Algorithm::EdDSA);
    policy.leeway = 0;
    policy.set_issuer(&[iss]);
    policy.set_audience(&[aud]);
    policy
        .required_spec_claims
        .extend(["iss".into(), "aud".into()]);
    let claims = decode::<Envelope<T>>(token, key, &policy)
        .map_err(|_| ApiError::unavailable())?
        .claims;
    if claims.exp > now().saturating_add(LIFETIME) {
        return Err(ApiError::unavailable());
    }
    Ok(claims)
}

fn now() -> u64 {
    Utc::now().timestamp().try_into().unwrap_or_default()
}
