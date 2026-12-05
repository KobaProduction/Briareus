//! Preserve the on-disk Fernet credential format, including existing keys.
use anyhow::{Result, anyhow};
use fernet::Fernet;
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct CredentialCipher(Fernet);

impl CredentialCipher {
    pub fn new(key: &str) -> Result<Self> {
        Fernet::new(key.trim())
            .map(Self)
            .ok_or_else(|| anyhow!("CONTROL_PANEL_ENCRYPTION_KEY must be a Fernet key"))
    }

    pub fn encrypt(&self, plaintext: &str) -> String {
        self.0.encrypt(plaintext.as_bytes())
    }

    // No TTL: saved account credentials have no age-based expiration.
    pub fn decrypt(&self, ciphertext: &str) -> Result<Zeroizing<String>> {
        let bytes = Zeroizing::new(
            self.0
                .decrypt(ciphertext)
                .map_err(|_| anyhow!("stored credential cannot be decrypted with current key"))?,
        );
        let plaintext = std::str::from_utf8(&bytes)
            .map_err(|_| anyhow!("stored credential cannot be decrypted with current key"))?;
        Ok(Zeroizing::new(plaintext.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_do_not_expire_and_wrong_keys_fail_closed() {
        let key = Fernet::generate_key();
        let cipher = CredentialCipher::new(&key).unwrap();
        let old = cipher.encrypt("ключ");
        assert_eq!(&**cipher.decrypt(&old).unwrap(), "ключ");
        let a = cipher.encrypt("secret");
        let b = cipher.encrypt("secret");
        assert_ne!(a, b);
        assert_eq!(&**cipher.decrypt(&a).unwrap(), "secret");
        assert!(
            CredentialCipher::new(&Fernet::generate_key())
                .unwrap()
                .decrypt(&a)
                .is_err()
        );
        assert!(cipher.decrypt("invalid").is_err());
        assert!(CredentialCipher::new("invalid").is_err());
    }
}
