//! JWA ES512 verification using the existing AWS-LC cryptographic backend.
//! Coordinates and the JOSE signature use the fixed-width P-521 encoding.
use aws_lc_rs::signature::{ECDSA_P521_SHA512_FIXED, UnparsedPublicKey};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;

use crate::{INVALID_SIGNATURE, TokenError};

/// Check the intended usage and exact algorithm of a public JWK.
pub(crate) fn check_key_policy(jwk: &Value, algorithm: &str) -> Result<(), TokenError> {
    let key = jwk.as_object().ok_or(INVALID_SIGNATURE)?;
    if key
        .get("alg")
        .is_some_and(|v| v.as_str() != Some(algorithm))
        || key.get("use").is_some_and(|v| v.as_str() != Some("sig"))
        || key.get("key_ops").is_some_and(|v| {
            !v.as_array().is_some_and(|ops| {
                ops.iter().all(Value::is_string)
                    && ops.iter().any(|op| op.as_str() == Some("verify"))
            })
        })
    {
        return Err(INVALID_SIGNATURE);
    }
    Ok(())
}

fn p521_coordinate(jwk: &Value, name: &str) -> Result<[u8; 66], TokenError> {
    let coordinate = jwk
        .get(name)
        .and_then(Value::as_str)
        .ok_or(INVALID_SIGNATURE)?;
    URL_SAFE_NO_PAD
        .decode(coordinate)
        .map_err(|_| INVALID_SIGNATURE)?
        .try_into()
        .map_err(|_| INVALID_SIGNATURE)
}

fn p521_uncompressed_point(jwk: &Value) -> Result<[u8; 133], TokenError> {
    let mut point = [0u8; 133];
    point[0] = 4;
    point[1..67].copy_from_slice(&p521_coordinate(jwk, "x")?);
    point[67..].copy_from_slice(&p521_coordinate(jwk, "y")?);
    Ok(point)
}

/// Verify an ES512 JWS signing input against a P-521 public JWK. This function
/// verifies only the signature; callers enforce issuer, audience and lifetime.
pub fn verify_es512(jwk: &Value, input: &[u8], signature: &[u8]) -> Result<(), TokenError> {
    check_key_policy(jwk, "ES512")?;
    if jwk.get("kty").and_then(Value::as_str) != Some("EC")
        || jwk.get("crv").and_then(Value::as_str) != Some("P-521")
        || signature.len() != 132
    {
        return Err(INVALID_SIGNATURE);
    }
    let point = p521_uncompressed_point(jwk)?;
    UnparsedPublicKey::new(&ECDSA_P521_SHA512_FIXED, point)
        .verify(input, signature)
        .map_err(|_| INVALID_SIGNATURE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn es512_does_not_accept_wrong_curve_or_unverified_key_usage() {
        let jwk = json!({"kty":"EC","crv":"P-256","alg":"ES512"});
        assert_eq!(
            verify_es512(&jwk, b"message", &[0; 132]),
            Err(INVALID_SIGNATURE)
        );
        let jwk = json!({"kty":"EC","crv":"P-521","key_ops":["sign"]});
        assert_eq!(check_key_policy(&jwk, "ES512"), Err(INVALID_SIGNATURE));
    }

    #[test]
    fn p521_coordinates_must_have_exact_fixed_width() {
        let jwk =
            json!({"x": URL_SAFE_NO_PAD.encode([0u8; 65]), "y": URL_SAFE_NO_PAD.encode([0u8; 66])});
        assert_eq!(p521_uncompressed_point(&jwk), Err(INVALID_SIGNATURE));
    }
}
