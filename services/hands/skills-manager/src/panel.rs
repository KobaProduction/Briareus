//! Bounded, read-only Control Panel adapter. Never accept caller-selected URLs.
use anyhow::ensure;
use briareus_hand_core::HandError;
use reqwest::{
    Client, Url,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::de::DeserializeOwned;
use std::time::Duration;

#[derive(Clone)]
pub struct Panel {
    http: Client,
    base: Url,
}
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
pub fn slug(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && !v.starts_with('-')
        && !v.ends_with('-')
        && !v.contains("--")
        && v.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}
pub fn digest(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub fn path(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 512
        && !v.contains('\\')
        && !v.chars().any(|c| c.is_control())
        && !v
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == ".." || p.eq_ignore_ascii_case(".git"))
}
impl Panel {
    pub fn new(base: &str, token: &str) -> anyhow::Result<Self> {
        let base = Url::parse(base)?;
        ensure!(
            matches!(base.scheme(), "http" | "https")
                && base.host_str().is_some()
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none()
                && base.path() == "/",
            "Invalid Control Panel origin"
        );
        ensure!(!token.is_empty(), "Control Panel service token required");
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| anyhow::anyhow!("Invalid service token"))?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        let http = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { http, base })
    }
    pub async fn get<T: DeserializeOwned>(
        &self,
        source: Option<&str>,
        operation: &str,
        query: &[(&str, String)],
    ) -> Result<T, HandError> {
        if source.is_some_and(|s| !slug(s)) {
            return Err(HandError::Invalid("invalid source identifier".into()));
        }
        let route = match (source, operation) {
            (None, "sources") => "/internal/skills/sources".to_owned(),
            (Some(source), "bootstrap" | "files" | "read") => {
                format!("/internal/skills/sources/{source}/{operation}")
            }
            _ => return Err(HandError::Configuration),
        };
        let mut url = self
            .base
            .join(&route)
            .map_err(|_| HandError::Configuration)?;
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(key, value)| (*key, value.as_str())));
        }
        let mut response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|_| HandError::Transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(match status.as_u16() {
                404 => HandError::Invalid("skill or source is not enabled or not found".into()),
                409 => HandError::Invalid(
                    "revision changed; discover current revision and restart read".into(),
                ),
                400 | 422 => HandError::Invalid("invalid skill query".into()),
                n => HandError::UpstreamStatus(n),
            });
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return Err(HandError::InvalidResponse);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| HandError::Transport)? {
            if chunk.len() > MAX_RESPONSE.saturating_sub(bytes.len()) {
                return Err(HandError::InvalidResponse);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| HandError::InvalidResponse)
    }
}
