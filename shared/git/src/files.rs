//! Shared file byte/encoding contract.
use crate::read::FileEncoding;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use briareus_hand_core::HandError;
use serde_json::{Value, json};

pub fn decode_content(content: &str) -> Result<Vec<u8>, HandError> {
    // GitHub wraps base64 lines; preserve the decoded bytes.
    let encoded: Vec<u8> = content
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    STANDARD
        .decode(encoded)
        .map_err(|_| HandError::InvalidResponse)
}
pub fn content_fields(data: &[u8], encoding: FileEncoding) -> Value {
    match encoding {
        FileEncoding::Utf8 => json!({"content":String::from_utf8_lossy(data)}),
        FileEncoding::Base64 => json!({"content_base64":STANDARD.encode(data)}),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_bytes_and_lossy_text() {
        let bytes = decode_content("Yf8A\nYg==").unwrap();
        assert_eq!(bytes, b"a\xff\0b");
        assert_eq!(
            content_fields(&bytes, FileEncoding::Base64),
            json!({"content_base64":"Yf8AYg=="})
        );
        assert_eq!(
            content_fields(&bytes, FileEncoding::Utf8),
            json!({"content":"a\u{fffd}\0b"})
        );
        assert!(decode_content("bad!").is_err());
    }
}
