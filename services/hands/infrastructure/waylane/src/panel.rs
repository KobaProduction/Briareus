use briareus_hand_core::{HandError, ResolvedAccount};
use reqwest::{Client, Method, RequestBuilder, header::HeaderValue};
use serde_json::Value;
use std::time::Duration;

pub type Result<T> = std::result::Result<T, HandError>;
pub struct Panel {
    pub account: ResolvedAccount,
    http: Client,
    pub role: Value,
}

fn client(ca: Option<&str>) -> Result<Client> {
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(22))
        .user_agent("Briareus-WayLane/1");
    if let Some(pem) = ca {
        let certs = reqwest::Certificate::from_pem_bundle(pem.replace("\\n", "\n").as_bytes())
            .map_err(|_| HandError::Configuration)?;
        if certs.is_empty() {
            return Err(HandError::Configuration);
        }
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }
    builder.build().map_err(|_| HandError::Configuration)
}

async fn read(request: RequestBuilder) -> Result<Value> {
    let mut response = request.send().await.map_err(|_| HandError::Transport)?;
    match response.status().as_u16() {
        200..=299 => {}
        401 => return Err(HandError::Unauthorized),
        403 => return Err(HandError::Forbidden),
        code => return Err(HandError::UpstreamStatus(code)),
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| HandError::Transport)? {
        if data.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(HandError::InvalidResponse);
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| HandError::InvalidResponse)
}

fn secure_url(url: &reqwest::Url) -> bool {
    let test_origin = cfg!(test) && url.host_str() == Some("127.0.0.1") && url.scheme() == "http";
    (url.scheme() == "https" || test_origin)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn validate_account(account: &ResolvedAccount) -> Result<()> {
    if !account.enabled
        || account.provider != "waylane"
        || account.auth_type != "waylane_api_key"
        || !account.verify_tls
        || account.credential.is_empty()
    {
        return Err(HandError::AccountUnavailable);
    }
    let url = reqwest::Url::parse(&account.base_url).map_err(|_| HandError::Configuration)?;
    if !secure_url(&url) || url.path() != "/" {
        return Err(HandError::Configuration);
    }
    Ok(())
}

impl Panel {
    pub async fn connect(account: ResolvedAccount) -> Result<Self> {
        validate_account(&account)?;
        let http = client(account.ca_cert_pem.as_deref())?;
        let mut panel = Self {
            http,
            account,
            role: Value::Null,
        };
        let mut me = panel.get("/api/admin").await?;
        if me["id"].as_u64().unwrap_or(0) == 0 || !me["role"].is_object() {
            return Err(HandError::InvalidResponse);
        }
        panel.role = me["role"].take();
        Ok(panel)
    }
    pub fn level(&self, resource: &str, action: &str) -> u64 {
        let v = &self.role["permissions"][resource][action];
        if self.role["is_owner"] == true || v == true {
            return 2;
        }
        v["scope"].as_u64().filter(|n| *n <= 2).unwrap_or(0)
    }
    pub fn require(&self, resource: &str, action: &str) -> Result<()> {
        if self.level(resource, action) == 0 {
            return Err(HandError::Forbidden);
        }
        Ok(())
    }
    fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        let mut key = HeaderValue::from_str(&self.account.credential)
            .map_err(|_| HandError::Configuration)?;
        key.set_sensitive(true);
        Ok(self
            .http
            .request(
                method,
                format!("{}{path}", self.account.base_url.trim_end_matches('/')),
            )
            .header("X-Api-Key", key)
            .header("Accept", "application/json"))
    }
    pub async fn get(&self, path: &str) -> Result<Value> {
        read(self.request(Method::GET, path)?).await
    }
    pub async fn submit(&self, method: Method, path: &str, body: &Value) -> Result<Value> {
        read(self.request(method, path)?.json(body)).await
    }
}

fn feed_url(link: &str, origin: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(link).map_err(|_| HandError::InvalidResponse)?;
    if !secure_url(&url) || url.origin().ascii_serialization() != origin {
        return Err(HandError::Configuration);
    }
    Ok(url)
}

// Use a separate client for the exact operator-approved feed origin. No API credentials.
pub async fn feed(link: &str, origin: &str, hwid: &str, agent: &str) -> Result<Value> {
    let url = feed_url(link, origin)?;
    if hwid.is_empty() || agent.is_empty() {
        return Err(HandError::Configuration);
    }
    let mut device = HeaderValue::from_str(hwid).map_err(|_| HandError::Configuration)?;
    device.set_sensitive(true);
    read(
        client(None)?
            .get(url)
            .header("X-HWID", device)
            .header("User-Agent", agent)
            .header("Accept", "application/json"),
    )
    .await
}
