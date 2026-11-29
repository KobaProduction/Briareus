//! Extend the OIDC SDK's key implementation with the shared ES512 signature
//! verifier. The SDK still owns ID-token issuer/audience/nonce validation.
use briareus_oidc_verifier_rs::verify_es512;
use openidconnect::{
    JsonWebKey, JsonWebKeyAlgorithm, JsonWebKeyId, SignatureVerificationError,
    core::{CoreJsonWebKey, CoreJsonWebKeyType, CoreJsonWebKeyUse, CoreJwsSigningAlgorithm},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ProviderKey {
    #[serde(flatten)]
    key: CoreJsonWebKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_ops: Option<Vec<String>>,
}

impl JsonWebKey for ProviderKey {
    type KeyUse = CoreJsonWebKeyUse;
    type SigningAlgorithm = CoreJwsSigningAlgorithm;

    fn key_id(&self) -> Option<&JsonWebKeyId> {
        self.key.key_id()
    }
    fn key_type(&self) -> &CoreJsonWebKeyType {
        self.key.key_type()
    }
    fn key_use(&self) -> Option<&CoreJsonWebKeyUse> {
        self.key.key_use()
    }
    fn signing_alg(&self) -> JsonWebKeyAlgorithm<&Self::SigningAlgorithm> {
        self.key.signing_alg()
    }
    fn new_symmetric(key: Vec<u8>) -> Self {
        Self {
            key: CoreJsonWebKey::new_symmetric(key),
            key_ops: None,
        }
    }

    fn verify_signature(
        &self,
        algorithm: &Self::SigningAlgorithm,
        input: &[u8],
        signature: &[u8],
    ) -> Result<(), SignatureVerificationError> {
        if self
            .key_ops
            .as_ref()
            .is_some_and(|ops| !ops.iter().any(|op| op == "verify"))
        {
            return Err(SignatureVerificationError::InvalidKey(
                "JWK disallows verification".into(),
            ));
        }
        if *algorithm == CoreJwsSigningAlgorithm::EcdsaP521Sha512 {
            let jwk = serde_json::to_value(self)
                .map_err(|_| SignatureVerificationError::InvalidKey("Invalid ES512 JWK".into()))?;
            verify_es512(&jwk, input, signature).map_err(|_| {
                SignatureVerificationError::CryptoError("ES512 signature rejected".into())
            })
        } else {
            self.key.verify_signature(algorithm, input, signature)
        }
    }

    fn hash_bytes(
        &self,
        bytes: &[u8],
        algorithm: &Self::SigningAlgorithm,
    ) -> Result<Vec<u8>, String> {
        self.key.hash_bytes(bytes, algorithm)
    }
}
