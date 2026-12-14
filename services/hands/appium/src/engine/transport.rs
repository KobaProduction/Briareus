//! Bounded W3C HTTP transport for the operator-approved Appium endpoint.
//! Connection failures are known-unavailable; all post-dispatch ambiguity is
//! retained so the session owner can keep the device fenced.
use super::WebDriver;
use crate::Error;
use reqwest::{Client as Http, Method, RequestBuilder, Response, StatusCode};
use serde_json::Value;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
const CREATE_TIMEOUT: Duration = Duration::from_secs(210);
const MAX_REPLY: usize = 8 * 1024 * 1024;

pub(super) fn http_client() -> Result<Http, Error> {
    Http::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| Error::Configuration)
}

fn request_timeout(method: &Method, segments: &[&str]) -> Duration {
    if *method == Method::POST && segments == ["session"] {
        CREATE_TIMEOUT
    } else {
        REQUEST_TIMEOUT
    }
}

fn attach_payload(builder: RequestBuilder, payload: Option<Value>) -> RequestBuilder {
    match payload {
        Some(value) => builder.json(&value),
        None => builder,
    }
}

async fn send_request(builder: RequestBuilder) -> Result<Response, Error> {
    builder.send().await.map_err(|error| {
        if error.is_connect() {
            Error::Unavailable
        } else {
            Error::Uncertain
        }
    })
}

fn append_bounded_chunk(body: &mut Vec<u8>, chunk: &[u8]) -> Result<(), Error> {
    if chunk.len() > MAX_REPLY.saturating_sub(body.len()) {
        return Err(Error::ResponseLimit);
    }
    body.extend_from_slice(chunk);
    Ok(())
}

async fn response_body(mut response: Response) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Uncertain)? {
        append_bounded_chunk(&mut body, &chunk)?;
    }
    Ok(body)
}

fn decode_w3c_reply(status: StatusCode, bytes: &[u8]) -> Result<Option<Value>, Error> {
    let reply: Value = serde_json::from_slice(bytes).map_err(|_| Error::Uncertain)?;
    if !status.is_success() || reply["value"].get("error").is_some() {
        return Ok(None);
    }
    let value = reply.get("value").ok_or(Error::Uncertain)?;
    Ok(Some(value.clone()))
}

async fn decode_response(response: Response) -> Result<Option<Value>, Error> {
    let status = response.status();
    let body = response_body(response).await?;
    decode_w3c_reply(status, &body)
}

impl WebDriver {
    pub(super) async fn request(
        &self,
        method: Method,
        segments: &[&str],
        payload: Option<Value>,
    ) -> Result<Option<Value>, Error> {
        let url = self.endpoint(segments)?;
        let timeout = request_timeout(&method, segments);
        let builder = self.http.request(method, url).timeout(timeout);
        let response = send_request(attach_payload(builder, payload)).await?;
        decode_response(response).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_android_session_creation_does_not_inflate_other_command_deadlines() {
        assert_eq!(request_timeout(&Method::POST, &["session"]), CREATE_TIMEOUT);
        assert_eq!(CREATE_TIMEOUT, Duration::from_secs(210));
        for (method, segments) in [
            (Method::GET, vec!["status"]),
            (Method::GET, vec!["session", "fixture", "source"]),
            (Method::DELETE, vec!["session", "fixture"]),
            (Method::POST, vec!["session", "fixture", "back"]),
        ] {
            assert_eq!(request_timeout(&method, &segments), REQUEST_TIMEOUT);
        }
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(90));
    }

    fn assert_success_and_rejection_envelopes() {
        let success = decode_w3c_reply(StatusCode::OK, br#"{"value":null}"#).unwrap();
        assert_eq!(success, Some(Value::Null));
        let rejected =
            decode_w3c_reply(StatusCode::OK, br#"{"value":{"error":"no such element"}}"#).unwrap();
        assert_eq!(rejected, None);
        let http_error = decode_w3c_reply(
            StatusCode::BAD_GATEWAY,
            br#"{"value":{"error":"unknown error"}}"#,
        )
        .unwrap();
        assert_eq!(http_error, None);
    }

    fn assert_malformed_envelopes_are_uncertain() {
        assert_eq!(
            decode_w3c_reply(StatusCode::OK, br#"{"sessionId":"missing-value"}"#),
            Err(Error::Uncertain)
        );
        assert_eq!(
            decode_w3c_reply(StatusCode::OK, b"not-json"),
            Err(Error::Uncertain)
        );
    }

    #[test]
    fn response_decoding_distinguishes_rejection_from_uncertain_outcomes() {
        assert_success_and_rejection_envelopes();
        assert_malformed_envelopes_are_uncertain();
    }

    #[test]
    fn response_body_limit_is_enforced_before_buffer_growth() {
        let mut body = vec![0u8; MAX_REPLY - 1];
        assert_eq!(
            append_bounded_chunk(&mut body, &[1, 2]),
            Err(Error::ResponseLimit)
        );
        assert_eq!(body.len(), MAX_REPLY - 1);
        append_bounded_chunk(&mut body, &[1]).unwrap();
        assert_eq!(body.len(), MAX_REPLY);
    }
}
