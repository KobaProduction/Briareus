//! Bounded authenticated Panel client for Analyzer-G-owned vocabulary settings.
//! No Panel database, duplicate policy store, or runtime dependency on this client.
use crate::{admin::ApiError, identity::ServiceToken};
use reqwest::{
    Client, Method, Url,
    header::{AUTHORIZATION, HeaderMap},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub(super) const ORIGIN: &str = "http://analysis-g-mcp-hand:8000";
const PATH: &str = "/internal/analysis-g/v1/vocabulary";
const RESPONSE_LIMIT: usize = 2048;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Vocabulary {
    Command,
    Standard,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub vocabulary: Vocabulary,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub vocabulary: Vocabulary,
}

pub(super) fn client(token: &ServiceToken) -> Result<Client, ApiError> {
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        token.header().map_err(|_| ApiError::unavailable())?,
    );
    Client::builder()
        .default_headers(headers)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| ApiError::unavailable())
}

fn response_error(status: reqwest::StatusCode) -> ApiError {
    match status.as_u16() {
        400 | 422 => ApiError::validation("invalid Analyzer-G vocabulary setting"),
        _ => ApiError::unavailable(),
    }
}

async fn limited(mut response: reqwest::Response) -> Result<Snapshot, ApiError> {
    if response
        .content_length()
        .is_some_and(|size| size > RESPONSE_LIMIT as u64)
    {
        return Err(ApiError::unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ApiError::unavailable())?
    {
        append_bounded(&mut bytes, &chunk)?;
    }
    decode_snapshot(&bytes)
}

fn append_bounded(bytes: &mut Vec<u8>, chunk: &[u8]) -> Result<(), ApiError> {
    if chunk.len() > RESPONSE_LIMIT.saturating_sub(bytes.len()) {
        return Err(ApiError::unavailable());
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

fn decode_snapshot(bytes: &[u8]) -> Result<Snapshot, ApiError> {
    let value: Snapshot = serde_json::from_slice(bytes).map_err(|_| ApiError::unavailable())?;
    Ok(value)
}

async fn request(
    token: &ServiceToken,
    method: Method,
    payload: Option<&Update>,
) -> Result<Snapshot, ApiError> {
    let origin = Url::parse(ORIGIN).map_err(|_| ApiError::unavailable())?;
    let url = origin.join(PATH).map_err(|_| ApiError::unavailable())?;
    let mut command = client(token)?.request(method, url);
    if let Some(payload) = payload {
        command = command.json(payload);
    }
    let response = command.send().await.map_err(|_| ApiError::unavailable())?;
    if !response.status().is_success() {
        return Err(response_error(response.status()));
    }
    limited(response).await
}

pub async fn read(token: &ServiceToken) -> Result<Snapshot, ApiError> {
    request(token, Method::GET, None).await
}

pub async fn update(token: &ServiceToken, value: Update) -> Result<Snapshot, ApiError> {
    request(token, Method::PUT, Some(&value)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use reqwest::StatusCode;

    #[test]
    fn response_accumulator_refuses_bytes_past_the_exact_limit() {
        let mut bytes = vec![0; 2047];
        assert!(append_bounded(&mut bytes, &[1, 2]).is_err());
        assert_eq!(bytes.len(), 2047);
        assert!(append_bounded(&mut bytes, &[1]).is_ok());
        assert_eq!(bytes.len(), 2048);
        assert!(append_bounded(&mut bytes, &[2]).is_err());
        assert_eq!(bytes.len(), 2048);
        assert_eq!(bytes.last(), Some(&1));
    }

    #[test]
    fn vocabulary_update_dto_has_a_closed_shape() {
        let good = br#"{"vocabulary":"standard"}"#;
        assert!(serde_json::from_slice::<Update>(good).is_ok());
        for invalid in [
            br#"{"vocabulary":"invalid"}"#.as_slice(),
            br#"{"vocabulary":false}"#.as_slice(),
            br#"{"vocabulary":"standard","expected_revision":1}"#.as_slice(),
        ] {
            assert!(serde_json::from_slice::<Update>(invalid).is_err());
        }
    }

    #[test]
    fn vocabulary_snapshot_has_only_selected_mode() {
        let good = decode_snapshot(br#"{"vocabulary":"standard"}"#).unwrap();
        assert!(matches!(good.vocabulary, Vocabulary::Standard));
        for invalid in [
            br#"{"vocabulary":"invalid"}"#.as_slice(),
            br#"{"vocabulary":false}"#.as_slice(),
            b"{".as_slice(),
        ] {
            assert!(decode_snapshot(invalid).is_err());
        }
    }

    #[test]
    fn vocabulary_owner_status_preserves_validation_and_unavailability() {
        let cases = [
            (StatusCode::BAD_REQUEST, StatusCode::UNPROCESSABLE_ENTITY),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ];
        for (incoming, expected) in cases {
            assert_eq!(response_error(incoming).into_response().status(), expected);
        }
    }
}
