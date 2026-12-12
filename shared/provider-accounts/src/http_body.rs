//! Bounded private HTTP reply reader shared by owner administration and provider verification.
//! Status provenance is classified by the caller before any body is decoded.
use crate::ProviderAccountError;

pub(crate) async fn bounded_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, ProviderAccountError> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(ProviderAccountError::Storage);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ProviderAccountError::Storage)?
    {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(ProviderAccountError::Storage);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
