//! Native W3C WebDriver/Appium adapter. The configured remote server owns
//! device automation; the Hand owns profile admission and session lifecycle.
use crate::{Error, profiles::Profile, sessions::Factory};
use reqwest::Client as Http;
use url::Url;

mod operations;
mod transport;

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
        let base = Url::parse(&profile.server_url).map_err(|_| Error::Configuration)?;
        let http = transport::http_client()?;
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

    fn session(&self) -> Result<&str, Error> {
        self.session_id.as_deref().ok_or(Error::NotOwned)
    }
}
