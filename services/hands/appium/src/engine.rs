//! Native, direct W3C WebDriver/Appium transport. No Node MCP server or
//! locally embedded Android/iOS driver runs inside the Briareus Hand.
//! Operator-owned profiles are the sole authority for remote endpoints.
use crate::{
    Error,
    profiles::Profile,
    sessions::{Client, Factory},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Client as Http, Method, StatusCode};
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
const CREATE_TIMEOUT: Duration = Duration::from_secs(210);

fn request_timeout(method: &Method, segments: &[&str]) -> Duration {
    if *method == Method::POST && segments == ["session"] {
        CREATE_TIMEOUT
    } else {
        REQUEST_TIMEOUT
    }
}
const MAX_REPLY: usize = 8 * 1024 * 1024;
const MAX_SCREENSHOT: usize = 5 * 1024 * 1024;
const W3C_ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";
const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, Default)]
pub struct HttpFactory;

pub struct WebDriver {
    profile: Profile,
    base: Url,
    http: Http,
    session_id: Option<String>,
}

impl Factory for HttpFactory {
    type Client = WebDriver;

    async fn start(&self, profile: &Profile) -> Result<WebDriver, Error> {
        // Profile validation happens before this factory. No caller-supplied
        // host/path/header or arbitrary Appium capabilities are ever accepted.
        let base = Url::parse(&profile.server_url).map_err(|_| Error::Configuration)?;
        let http = Http::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| Error::Configuration)?;
        Ok(WebDriver {
            profile: profile.clone(),
            base,
            http,
            session_id: None,
        })
    }
}

impl WebDriver {
    fn endpoint(&self, segments: &[&str]) -> Result<Url, Error> {
        let mut endpoint = self.base.clone();
        let mut url_segments = endpoint
            .path_segments_mut()
            .map_err(|_| Error::Configuration)?;
        url_segments.pop_if_empty();
        url_segments.extend(segments.iter().copied());
        drop(url_segments);
        Ok(endpoint)
    }

    async fn request(
        &self,
        method: Method,
        segments: &[&str],
        payload: Option<Value>,
    ) -> Result<Option<Value>, Error> {
        let url = self.endpoint(segments)?;
        let timeout = request_timeout(&method, segments);
        let mut builder = self.http.request(method, url).timeout(timeout);
        if let Some(json) = payload {
            builder = builder.json(&json);
        }
        let mut response = builder.send().await.map_err(|error| {
            if error.is_connect() {
                Error::Unavailable
            } else {
                Error::Uncertain
            }
        })?;
        let status: StatusCode = response.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Uncertain)? {
            if chunk.len() > MAX_REPLY.saturating_sub(bytes.len()) {
                return Err(Error::ResponseLimit);
            }
            bytes.extend_from_slice(&chunk);
        }
        // An unknown/malformed response may hide a completed mutation.
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Uncertain)?;
        if !status.is_success() || reply["value"].get("error").is_some() {
            return Ok(None);
        }
        // Even a successful HTTP status must use the W3C response envelope.
        if reply.get("value").is_none() {
            return Err(Error::Uncertain);
        }
        Ok(Some(reply["value"].clone()))
    }

    fn session(&self) -> Result<&str, Error> {
        self.session_id.as_deref().ok_or(Error::NotOwned)
    }

    async fn create(&mut self, arguments: Value) -> Result<CallToolResult, Error> {
        if self.session_id.is_some() || arguments != self.profile.create_arguments() {
            return Err(Error::InvalidOperation);
        }
        let caps = self.profile.capabilities();
        let reply = self
            .request(
                Method::POST,
                &["session"],
                Some(json!({"capabilities":{"alwaysMatch":caps,"firstMatch":[{}]}})),
            )
            .await?;
        let Some(value) = reply else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "Appium rejected the configured device session",
            )]));
        };
        let Some(id) = value["sessionId"].as_str().filter(|s| {
            !s.is_empty()
                && s.len() <= 256
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        }) else {
            return Err(Error::Uncertain);
        };
        self.session_id = Some(id.to_owned());
        // Do not leak the native Appium session ID through the public MCP API.
        Ok(CallToolResult::structured(json!({"created":true})))
    }

    async fn delete(&mut self) -> Result<CallToolResult, Error> {
        let id = self.session()?.to_owned();
        if self
            .request(Method::DELETE, &["session", &id], None)
            .await?
            .is_none()
        {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "Appium could not confirm deletion of the remote session",
            )]));
        }
        self.session_id = None;
        Ok(CallToolResult::structured(json!({"deleted":true})))
    }

    async fn operation(&self, tool: &str, arguments: Value) -> Result<CallToolResult, Error> {
        let id = self.session()?;
        let response: Option<()> = match tool {
            "appium_get_page_source" if arguments == json!({"saveToFile":false}) => {
                let v = self
                    .request(Method::GET, &["session", id, "source"], None)
                    .await?;
                match v {
                    Some(Value::String(xml)) if xml.len() <= 2 * 1024 * 1024 => {
                        return Ok(CallToolResult::structured(json!({"xml":xml})));
                    }
                    Some(_) => return Err(Error::ResponseLimit),
                    None => None,
                }
            }
            "appium_screenshot" if arguments == json!({"returnRawBase64":true}) => {
                let v = self
                    .request(Method::GET, &["session", id, "screenshot"], None)
                    .await?;
                match v {
                    Some(Value::String(encoded)) => {
                        if encoded.len() > (MAX_SCREENSHOT * 4 / 3) + 4 {
                            return Err(Error::ResponseLimit);
                        }
                        let png = STANDARD.decode(&encoded).map_err(|_| Error::Uncertain)?;
                        if png.len() > MAX_SCREENSHOT || !png.starts_with(PNG_HEADER) {
                            return Err(Error::ResponseLimit);
                        }
                        return Ok(CallToolResult::success(vec![ContentBlock::image(
                            encoded,
                            "image/png",
                        )]));
                    }
                    Some(_) => return Err(Error::Uncertain),
                    None => None,
                }
            }
            "appium_find_element" => {
                let strategy = arguments["strategy"]
                    .as_str()
                    .ok_or(Error::InvalidOperation)?;
                let selector = arguments["selector"]
                    .as_str()
                    .ok_or(Error::InvalidOperation)?;
                let v = self
                    .request(
                        Method::POST,
                        &["session", id, "element"],
                        Some(json!({"using":strategy,"value":selector})),
                    )
                    .await?;
                match v {
                    Some(value) => {
                        let found = value[W3C_ELEMENT_KEY].as_str().ok_or(Error::Uncertain)?;
                        if found.is_empty()
                            || found.len() > 256
                            || !found
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                        {
                            return Err(Error::Uncertain);
                        }
                        return Ok(CallToolResult::structured(json!({"elementId":found})));
                    }
                    None => None,
                }
            }
            "appium_gesture" if arguments["action"] == "tap" => {
                let element = arguments["elementUUID"]
                    .as_str()
                    .ok_or(Error::InvalidOperation)?;
                // The element identifier becomes one URL path segment. Reject
                // path separators and dot segments before issuing any request.
                if element.is_empty()
                    || element.len() > 256
                    || !element
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err(Error::InvalidOperation);
                }
                let v = self
                    .request(
                        Method::POST,
                        &["session", id, "element", element, "click"],
                        Some(json!({})),
                    )
                    .await?;
                if v.is_some() {
                    return Ok(CallToolResult::structured(json!({"tapped":true})));
                }
                None
            }
            "appium_gesture" if arguments == json!({"action":"back"}) => {
                let v = self
                    .request(Method::POST, &["session", id, "back"], Some(json!({})))
                    .await?;
                if v.is_some() {
                    return Ok(CallToolResult::structured(json!({"back":true})));
                }
                None
            }
            _ => return Err(Error::InvalidOperation),
        };
        if response.is_none() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "The Appium driver rejected this device operation",
            )]));
        }
        Err(Error::Uncertain)
    }
}

impl Client for WebDriver {
    async fn call(&mut self, tool: &'static str, args: Value) -> Result<CallToolResult, Error> {
        if tool == "appium_session_management" {
            return match args["action"].as_str() {
                Some("create") => self.create(args).await,
                Some("delete") if args == json!({"action":"delete"}) => self.delete().await,
                _ => Err(Error::InvalidOperation),
            };
        }
        self.operation(tool, args).await
    }

    async fn stop(&mut self) -> Result<(), Error> {
        // A successful explicit DELETE already released the remote WebDriver
        // session; no process exists locally and no implicit DELETE is retried.
        if self.session_id.is_some() {
            return Err(Error::Uncertain);
        }
        Ok(())
    }
}

#[cfg(test)]
mod timeout_tests {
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
}
