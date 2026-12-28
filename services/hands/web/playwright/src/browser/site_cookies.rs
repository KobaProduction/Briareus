use super::*;
use briareus_scheduler::{Action, Job, Outcome, Plan, Queue, now};
const COOKIE: &str = "clear_cookies";
const COOKIE_LIMIT: i64 = 256;

fn cookie_action(action: &Action) -> bool {
    match action {
        Action::Edit {
            plan: Plan::Once { at },
        } => *at > now(),
        Action::Edit {
            plan: Plan::Interval { seconds },
        } => *seconds >= 60,
        Action::Edit {
            plan: Plan::Idle { .. },
        } => false,
        _ => true,
    }
}

fn guard(job: &Job, action: &Action) -> bool {
    match job.kind.as_str() {
        COOKIE => valid_host(&job.resource_id) && cookie_action(action),
        "reap_tabs" => briareus_scheduler::maintenance_guard(job, action),
        "release_session" => matches!(action, Action::Run | Action::Cancel),
        _ => false,
    }
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with('.')
        && url::Host::parse(host).is_ok_and(|parsed| parsed.to_string() == host)
}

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

    async fn begin_cookie_effect<'a>(
        &'a self,
        job: Option<&'a Job>,
    ) -> Result<Option<(&'a Queue, &'a Job)>> {
        let Some(job) = job else { return Ok(None) };
        let queue = self.scheduler().ok_or(PolicyError::Storage)?;
        queue
            .begin_effect(job)
            .await
            .map_err(|_| PolicyError::Storage)?;

        Ok(Some((queue, job)))
    }

    async fn delete_cookie(&self, client: &Cdp, session: &str, cookie: &Value) -> Result<()> {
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
        Ok(())
    }

    async fn remove_site_cookies(
        &self,
        client: &Cdp,
        session: &str,
        host: &str,
        job: Option<&Job>,
    ) -> Result<()> {
        let cookies = self.profile_cookies(client).await?;
        let scheduled = self.begin_cookie_effect(job).await?;
        for cookie in cookies.iter().filter(|c| applies(host, c)) {
            self.delete_cookie(client, session, cookie).await?;
        }
        if let Some((queue, job)) = scheduled {
            queue
                .confirm_effect(job, "reload")
                .await
                .map_err(|_| PolicyError::Storage)?;
        }
        Ok(())
    }

    async fn clear_site(&self, client: &Cdp, host: &str) -> Result<()> {
        self.delete_site(client, host, None).await?;
        self.reload_site(client, host).await
    }

    async fn delete_site(&self, client: &Cdp, host: &str, job: Option<&Job>) -> Result<()> {
        let (targets, other) = self.read_targets(client).await?;
        let pages = targets.iter().filter(|p| p.default_page(&other));
        // A default-context target (including the idle tab) owns the Network domain.
        let target = pages.clone().next().ok_or(BrowserError::Protocol)?;
        let timeout = self.0.settings.timeout;
        let session = client.attach(&target.target_id, timeout).await?;
        let result = self.remove_site_cookies(client, &session, host, job).await;
        let _ = client.detach(&session, timeout).await;
        result
    }

    async fn reload_matching_frame(&self, client: &Cdp, session: &str, host: &str) -> Result<()> {
        let timeout = self.0.settings.timeout;
        let tree = client
            .call_session(Some(session), "Page.getFrameTree", json!({}), timeout)
            .await?;
        let frame = &tree["frameTree"]["frame"];
        let url = frame["url"].as_str().ok_or(BrowserError::Protocol)?;
        if site(url).as_deref() == Some(host) {
            // CDP rejects the reload if navigation changed the loader since this check.
            let loader = frame["loaderId"]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or(BrowserError::Protocol)?;
            let args = json!({"loaderId":loader});
            client
                .call_session(Some(session), "Page.reload", args, timeout)
                .await?;
        }
        Ok(())
    }

    async fn reload_site(&self, client: &Cdp, host: &str) -> Result<()> {
        let (targets, other) = self.read_targets(client).await?;
        let pages = targets.iter().filter(|p| p.default_page(&other));
        let timeout = self.0.settings.timeout;
        for page in pages.filter(|p| site(&p.url).as_deref() == Some(host)) {
            let session = client.attach(&page.target_id, timeout).await?;
            let result = self.reload_matching_frame(client, &session, host).await;
            let _ = client.detach(&session, timeout).await;
            result?;
        }
        Ok(())
    }

    pub async fn enable_scheduler(&self) -> anyhow::Result<()> {
        if let Some(queue) = Queue::open("playwright", guard).await? {
            queue.backfill_limit(COOKIE, COOKIE_LIMIT).await?;
            self.0
                .schedule
                .set(queue)
                .map_err(|_| anyhow::anyhow!("duplicate scheduler"))?;
        }
        Ok(())
    }

    pub fn scheduler(&self) -> Option<&Queue> {
        self.0.schedule.get()
    }

    pub fn cookie_timer(&self, host: &str, at: i64) -> Result<Job> {
        if !valid_host(host) {
            return Err(BrowserError::Protocol);
        }
        let mut job =
            Job::new(COOKIE, host, Plan::Once { at }).map_err(|_| PolicyError::Invalid)?;
        job.generation = self
            .profile_generation(true)?
            .ok_or(BrowserError::ProfileReset)?;
        Ok(job)
    }

    pub async fn expire_site(&self, job: &Job) -> Outcome {
        let _lock = self.0.operator_changes.lock().await;
        if !valid_host(&job.resource_id) {
            return Outcome::Cancelled;
        }
        match self.profile_generation(false) {
            Ok(Some(id)) if job.generation == id => {}
            Ok(_) => return Outcome::Cancelled,
            Err(_) => return Outcome::Blocked("profile_identity"),
        }

        self.expire_verified_site(job).await
    }

    async fn expire_verified_site(&self, job: &Job) -> Outcome {
        let client = match self.0.lifecycle.ensure().await {
            Ok(client) => client,
            Err(LifecycleError::Stopped) => return Outcome::Deferred(now() + 30_000),
            Err(_) => return Outcome::Retry("browser_lifecycle"),
        };
        if job.resume.as_deref() != Some("reload")
            && let Err(e) = self.delete_site(&client, &job.resource_id, Some(job)).await
        {
            return Outcome::Retry(e.failure_category());
        }
        match self.reload_site(&client, &job.resource_id).await {
            Ok(()) => Outcome::Done,
            Err(e) => Outcome::RetryFrom("reload", e.failure_category()),
        }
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

    async fn schedule_persistent_site(&self, q: &Queue, host: &str, minutes: u16) -> Result<()> {
        if !valid_host(host) {
            return Err(BrowserError::Protocol);
        }
        if minutes == 0 {
            q.cancel(COOKIE, host)
                .await
                .map_err(|_| PolicyError::Storage)?;
        } else {
            let job = self.cookie_timer(host, now() + i64::from(minutes) * 60000)?;
            q.put(job, COOKIE_LIMIT)
                .await
                .map_err(|_| PolicyError::Storage)?;
        }
        Ok(())
    }

    async fn schedule_site(&self, host: &str, minutes: u16) -> Result<()> {
        if !matches!(minutes, 0 | 15 | 30 | 60 | 120 | 240) {
            return Err(BrowserError::Protocol);
        }
        if let Some(q) = self.scheduler() {
            return self.schedule_persistent_site(q, host, minutes).await;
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
        let _lock = self.0.operator_changes.lock().await;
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

    async fn cookie_deadlines(&self) -> Result<BTreeMap<String, u64>> {
        let timers = match self.scheduler() {
            Some(q) => q
                .active(COOKIE)
                .await
                .map_err(|_| PolicyError::Storage)?
                .into_iter()
                .map(|(key, ts)| (key, ts as u64))
                .collect(),
            None => self.0.cookie_timers.lock().await.clone(),
        };
        Ok(timers)
    }

    async fn site_rows(&self, client: &Cdp, selected: String) -> Result<Vec<Value>> {
        let cookies = self.profile_cookies(client).await?;
        let rows = self.0.tabs.summaries(&self.0.policy.snapshot()?, true)?;
        let timers = self.cookie_deadlines().await?;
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
