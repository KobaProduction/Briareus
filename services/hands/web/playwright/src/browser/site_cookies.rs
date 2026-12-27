use super::*;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn site(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some(url.host_str()?.to_owned())
}

fn applies(host: &str, cookie: &Value) -> bool {
    let Some(domain) = cookie["domain"].as_str() else {
        return false;
    };
    !host.is_empty()
        && (domain == host
            || domain
                .strip_prefix('.')
                .is_some_and(|root| host == root || host.ends_with(domain)))
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct SiteRequest {
    #[serde(default)]
    page_id: String,
    #[serde(default)]
    host: String,
    action: String,
    #[serde(default)]
    minutes: u16,
}
impl Browser {
    async fn profile_cookies(&self, client: &Cdp) -> Result<Vec<Value>> {
        let mut reply = client
            .call("Storage.getCookies", json!({}), self.0.settings.timeout)
            .await?;
        reply["cookies"]
            .as_array_mut()
            .map(std::mem::take)
            .ok_or(BrowserError::Protocol)
    }

    async fn remove_site_cookies(&self, client: &Cdp, session: &str, host: &str) -> Result<()> {
        let cookies = self.profile_cookies(client).await?;
        for cookie in cookies.iter().filter(|c| applies(host, c)) {
            let mut args = Self::cookie_deletion_args(cookie)?;
            if cookie["partitionKey"].is_object() {
                args["partitionKey"] = cookie["partitionKey"].clone();
            }
            client
                .call_session(
                    Some(session),
                    "Network.deleteCookies",
                    args,
                    self.0.settings.timeout,
                )
                .await?;
        }
        Ok(())
    }

    async fn clear_site(&self, client: &Cdp, host: &str) -> Result<()> {
        let (targets, other) = self.read_targets(client).await?;
        let pages = targets.iter().filter(|p| p.default_page(&other));
        // A default-context target (including the idle tab) owns the Network domain.
        let target = pages.clone().next().ok_or(BrowserError::Protocol)?;
        let timeout = self.0.settings.timeout;
        let session = client.attach(&target.target_id, timeout).await?;
        let result = self.remove_site_cookies(client, &session, host).await;
        let _ = client.detach(&session, timeout).await;
        result?;
        for page in pages.filter(|p| site(&p.url).as_deref() == Some(host)) {
            if let Ok(s) = client.attach(&page.target_id, timeout).await {
                let _ = client
                    .call_session(Some(&s), "Page.reload", json!({}), timeout)
                    .await;
                let _ = client.detach(&s, timeout).await;
            }
        }
        Ok(())
    }

    async fn expire_sites(&self) {
        let mut timers = self.0.cookie_timers.lock().await;
        let Some(client) = self.0.lifecycle.attached() else {
            return;
        };
        let due: Vec<_> = timers
            .iter()
            .filter(|(_, end)| **end <= now_ms())
            .map(|(h, _)| h.clone())
            .collect();
        for host in due {
            if self.clear_site(&client, &host).await.is_ok() {
                timers.remove(&host);
            }
        }
    }

    async fn schedule_site(&self, host: &str, minutes: u16) -> Result<()> {
        if !matches!(minutes, 0 | 15 | 30 | 60 | 120 | 240) {
            return Err(BrowserError::Protocol);
        }
        let mut timers = self.0.cookie_timers.lock().await;
        if minutes == 0 {
            timers.remove(host);
            return Ok(());
        }
        if timers.len() >= 256 && !timers.contains_key(host) {
            return Err(BrowserError::Protocol);
        }
        timers.insert(host.to_owned(), now_ms() + u64::from(minutes) * 60000);
        self.start_cookie_worker();
        Ok(())
    }
    fn start_cookie_worker(&self) {
        self.0.cookie_worker.call_once(|| {
            let weak = Arc::downgrade(&self.0);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let Some(inner) = weak.upgrade() else { break };
                    Browser(inner).expire_sites().await;
                }
            });
        });
    }
    pub(crate) async fn site_cookies(
        &self,
        token: &str,
        request: &SiteRequest,
    ) -> Result<Vec<Value>> {
        let selected = self.0.tabs.selected(token)?;
        let client = self.ensure().await?;
        if request.action != "list" {
            self.update_site(&client, request).await?;
        }
        self.site_rows(&client, selected).await
    }
    async fn update_site(&self, client: &Cdp, request: &SiteRequest) -> Result<()> {
        let page = request.page_id.as_str();
        let host = request.host.as_str();
        let info = self
            .0
            .tabs
            .summary(page, &self.0.policy.snapshot()?, true)?;
        if site(info["url"].as_str().unwrap_or_default()).as_deref() != Some(host) {
            return Err(BrowserError::Url);
        }
        match request.action.as_str() {
            "timer" => self.schedule_site(host, request.minutes).await?,
            "cookies" => self.clear_site(client, host).await?,
            _ => return Err(BrowserError::Protocol),
        }
        Ok(())
    }
    async fn site_rows(&self, client: &Cdp, selected: String) -> Result<Vec<Value>> {
        let cookies = self.profile_cookies(client).await?;
        let rows = self.0.tabs.summaries(&self.0.policy.snapshot()?, true)?;
        let timers = self.0.cookie_timers.lock().await;
        Ok(rows
            .iter()
            .map(|row| {
                let host = site(row["url"].as_str().unwrap_or_default()).unwrap_or_default();
                let count = cookies.iter().filter(|c| applies(&host, c)).count();
                json!({
                    "page": row["page_id"], "id":"default", "host":host,
                    "title":row["title"], "lastActivity":row["last_activity_ms"],
                    "active":row["page_id"]==selected, "count":count,
                    "expires":timers.get(&host).copied().unwrap_or_default(),
                    "shared":rows.len(), "managed":true
                })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn site_cookie_scope() {
        assert_eq!(
            site("https://SHOP.Example.org:8443/path").as_deref(),
            Some("shop.example.org")
        );
        assert_eq!(site("about:blank"), None);
        assert_eq!(site("chrome://settings"), None);
        let shared = json!({"domain":".example.org"});
        assert!(applies("shop.example.org", &shared));
        assert!(applies("example.org", &shared));
        assert!(!applies("badexample.org", &shared));
        assert!(!applies(
            "shop.example.org",
            &json!({"domain":"example.org"})
        ));
    }
}
