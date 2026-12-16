//! An owned, flattened CDP page session. All actions use the native browser
//! transport; dropping a session never closes the underlying page or browser.
use crate::{
    cdp::{Cdp, CdpError, Event},
    tabs::Tabs,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::{Mutex, OwnedMutexGuard, broadcast},
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Error)]
pub enum PageError {
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error("browser page evaluation failed")]
    Evaluation,
    #[error("browser navigation failed: {0}")]
    Navigation(String),
    #[error("browser page load deadline exceeded")]
    LoadTimeout,
    #[error("browser event stream lost events; state is unknown")]
    EventLoss,
    #[error("invalid browser page response")]
    Protocol,
    #[error("browser element ref is stale or ambiguous; take a new browser_snapshot")]
    StaleRef,
    #[error(
        "browser click blocked by another element; close the overlay or take a new browser_snapshot"
    )]
    Overlay,
    #[error("browser input rejected")]
    Input,
    #[error("browser page worker stopped")]
    Worker,
}
type Result<T> = std::result::Result<T, PageError>;

/// Retain the CDP attachment for the lifetime of a managed target. Emulation
/// and event configuration belong to the attachment, not to an MCP call.
pub struct PageConnection {
    cdp: Cdp,
    id: String,
    timeout: Duration,
    operation: Arc<Mutex<()>>,
    target_gone: AtomicBool,
    session_lost: AtomicBool,
    monitor: CancellationToken,
    monitored: Arc<AtomicBool>,
    monitor_started: AtomicBool,
}
struct DetachObserver {
    page: std::sync::Weak<PageConnection>,
    cdp: Cdp,
    cancel: CancellationToken,
    events: broadcast::Receiver<Event>,
    target_id: String,
    session_id: String,
}

impl DetachObserver {
    fn start(page: &Arc<PageConnection>, target_id: String, events: broadcast::Receiver<Event>) {
        let observer = Self {
            page: Arc::downgrade(page),
            cdp: page.cdp.clone(),
            cancel: page.monitor.clone(),
            events,
            target_id,
            session_id: page.id.clone(),
        };
        tokio::spawn(observer.watch());
    }

    fn lost(&self, result: std::result::Result<Event, broadcast::error::RecvError>) -> bool {
        let Ok(event) = result else {
            return true;
        };
        match event.method.as_str() {
            "Target.detachedFromTarget" => event.params["sessionId"] == self.session_id,
            "Target.targetDestroyed" | "Target.targetCrashed" => {
                event.params["targetId"] == self.target_id
            }
            "Inspector.detached" | "Inspector.targetCrashed" => {
                event.session_id.as_deref() == Some(self.session_id.as_str())
            }
            _ => false,
        }
    }

    async fn watch(mut self) {
        loop {
            let result = tokio::select! {
                _ = self.cancel.cancelled() => break,
                _ = self.cdp.closed() => break,
                event = self.events.recv() => event,
            };
            if self.lost(result) {
                if let Some(page) = self.page.upgrade() {
                    page.invalidate_attachment();
                }
                break;
            }
        }
    }
}

fn activity_script(binding: &str) -> String {
    format!(
        r#"(() => {{
            let last = -1000;
            for (const event of ['pointerdown','keydown','input','wheel']) {{
                addEventListener(event, e => {{
                    if (!e.isTrusted || performance.now()-last<250) return;
                    last=performance.now();
                    globalThis[{}]('');
                }}, {{capture:true, passive:true}});
            }}
        }})()"#,
        json!(binding)
    )
}

struct ActivityObserver {
    cdp: Cdp,
    session_id: String,
    cancel: CancellationToken,
    monitored: Arc<AtomicBool>,
    events: broadcast::Receiver<Event>,
    tabs: Tabs,
    target: String,
    binding: String,
}

impl ActivityObserver {
    fn new(
        page: &PageConnection,
        tabs: Tabs,
        target: String,
        binding: String,
        events: broadcast::Receiver<Event>,
    ) -> Self {
        Self {
            cdp: page.cdp.clone(),
            session_id: page.id.clone(),
            cancel: page.monitor.clone(),
            monitored: page.monitored.clone(),
            events,
            tabs,
            target,
            binding,
        }
    }

    fn observed(&self, event: &Event) -> bool {
        event.session_id.as_deref() == Some(self.session_id.as_str())
            && ((event.method == "Runtime.bindingCalled" && event.params["name"] == self.binding)
                || event.method == "Page.frameNavigated")
    }

    async fn watch(mut self) {
        loop {
            let event = tokio::select! {
                _ = self.cancel.cancelled() => break,
                _ = self.cdp.closed() => break,
                event = self.events.recv() => event,
            };
            match event {
                Ok(event) if self.observed(&event) => self.tabs.touch(&self.target),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        // A lagged observer must never grant an unverified idle close.
        self.monitored.store(false, Ordering::Release);
        self.tabs.touch(&self.target);
    }
}

impl PageConnection {
    fn from_attachment(cdp: Cdp, id: String, timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            cdp,
            id,
            timeout,
            operation: Arc::new(Mutex::new(())),
            target_gone: AtomicBool::new(false),
            session_lost: AtomicBool::new(false),
            monitor: CancellationToken::new(),
            monitored: Arc::new(AtomicBool::new(false)),
            monitor_started: AtomicBool::new(false),
        })
    }

    fn invalidate_attachment(&self) {
        self.session_lost.store(true, Ordering::Release);
        self.monitored.store(false, Ordering::Release);
        self.monitor.cancel();
    }

    async fn configure_attachment(self: &Arc<Self>) -> Result<()> {
        let session = self.operation().await;
        session.call("Page.enable", json!({})).await?;
        session.call("Network.enable", json!({})).await?;
        session
            .call("Page.setLifecycleEventsEnabled", json!({"enabled":true}))
            .await?;
        Ok(())
    }

    async fn attach_owned(cdp: Cdp, target_id: String, deadline: Duration) -> Result<Arc<Self>> {
        // Listen before attach; otherwise an early detach could be missed.
        let events = cdp.target_events();
        let id = cdp.attach(&target_id, deadline).await?;
        let page = Self::from_attachment(cdp, id, deadline);
        DetachObserver::start(&page, target_id, events);
        page.configure_attachment().await?;
        Ok(page)
    }

    pub async fn attach(cdp: Cdp, target_id: String, deadline: Duration) -> Result<Arc<Self>> {
        // Spawn the owner task so cancellation cannot abandon a late attachment.
        tokio::spawn(Self::attach_owned(cdp, target_id, deadline))
            .await
            .map_err(|_| PageError::Worker)?
    }
    async fn enable_activity_binding(&self, binding: &str) -> Result<()> {
        self.cdp
            .call_session(Some(&self.id), "Runtime.enable", json!({}), self.timeout)
            .await?;
        self.cdp
            .call_session(
                Some(&self.id),
                "Runtime.addBinding",
                json!({"name":binding,"executionContextName":binding}),
                self.timeout,
            )
            .await?;
        Ok(())
    }

    async fn install_activity_script(&self, binding: &str, source: &str) -> Result<()> {
        self.cdp
            .call_session(
                Some(&self.id),
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source":source,"worldName":binding,"runImmediately":true}),
                self.timeout,
            )
            .await?;
        Ok(())
    }

    /// Trusted user activity is observed without exposing page contents.
    /// A failed or lagged observer must never allow an idle close.
    pub async fn monitor_activity(&self, tabs: Tabs, target: String) -> Result<()> {
        if self.monitor_started.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let binding = format!("__briareusActivity_{}", uuid::Uuid::new_v4().simple());
        let events = self.cdp.page_events(&self.id);
        let source = activity_script(&binding);
        self.enable_activity_binding(&binding).await?;
        self.install_activity_script(&binding, &source).await?;
        self.monitored.store(true, Ordering::Release);
        let observer = ActivityObserver::new(self, tabs, target, binding, events);
        tokio::spawn(observer.watch());
        Ok(())
    }
    pub fn activity_monitored(&self) -> bool {
        self.monitored.load(Ordering::Acquire) && self.matches(&self.cdp)
    }
    pub fn matches(&self, cdp: &Cdp) -> bool {
        !self.target_gone.load(Ordering::Acquire)
            && !self.session_lost.load(Ordering::Acquire)
            && self.cdp.alive()
            && self.cdp.same_connection(cdp)
    }
    /// Target closure implicitly detaches every CDP session. Do not send a
    /// detach request for a target already confirmed absent or closed.
    pub fn target_closed(&self) {
        self.target_gone.store(true, Ordering::Release);
        self.monitor.cancel();
        self.monitored.store(false, Ordering::Release);
    }
    pub async fn operation(self: &Arc<Self>) -> PageSession {
        let guard = self.operation.clone().lock_owned().await;
        PageSession {
            cdp: self.cdp.clone(),
            id: self.id.clone(),
            timeout: self.timeout,
            events: self.cdp.page_events(&self.id),
            _connection: self.clone(),
            _guard: guard,
        }
    }
}
impl Drop for PageConnection {
    fn drop(&mut self) {
        self.monitor.cancel();
        if self.target_gone.load(Ordering::Acquire) {
            return;
        }
        let id = self.id.clone();
        let cdp = self.cdp.clone();
        let deadline = self.timeout;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if cdp.alive()
                    && let Err(error) = cdp.detach(&id, deadline).await
                {
                    eprintln!("page CDP detach not confirmed; retaining shared transport: {error}");
                }
            });
        }
    }
}
pub struct PageSession {
    cdp: Cdp,
    id: String,
    events: broadcast::Receiver<Event>,
    timeout: Duration,
    _connection: Arc<PageConnection>,
    _guard: OwnedMutexGuard<()>,
}
fn snapshot_expression(text_limit: usize, element_limit: usize) -> Result<String> {
    let limits = serde_json::to_string(&json!({
        "textLimit": text_limit,
        "elementLimit": element_limit,
    }))
    .map_err(|_| PageError::Input)?;
    Ok(format!(
        "({})({})",
        include_str!("scripts/snapshot.js"),
        limits
    ))
}

fn screenshot_extent(content: &Value, key: &str) -> Result<f64> {
    content[key]
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0. && *value <= 32768.)
        .ok_or(PageError::Protocol)
}

fn screenshot_clip(metrics: &Value) -> Result<Value> {
    let content = &metrics["cssContentSize"];
    let width = screenshot_extent(content, "width")?;
    let height = screenshot_extent(content, "height")?;
    if width * height > 100_000_000. {
        return Err(PageError::Input);
    }
    Ok(json!({
        "x":content["x"].as_f64().unwrap_or(0.),
        "y":content["y"].as_f64().unwrap_or(0.),
        "width":width,"height":height,"scale":1
    }))
}

fn document_response<'a>(event: &'a Event, frame: &str) -> Option<(&'a str, Option<f64>)> {
    if event.method != "Network.responseReceived"
        || event.params["frameId"] != frame
        || event.params["type"] != "Document"
    {
        return None;
    }
    Some((
        event.params["loaderId"].as_str()?,
        event.params["response"]["status"].as_f64(),
    ))
}

fn loaded_frame<'a>(event: &'a Event, frame: &str) -> Option<&'a str> {
    (event.method == "Page.lifecycleEvent"
        && event.params["frameId"] == frame
        && event.params["name"] == "DOMContentLoaded")
        .then(|| event.params["loaderId"].as_str())
        .flatten()
}

fn prior_history_entry(history: &Value) -> Result<Option<i64>> {
    let index = history["currentIndex"]
        .as_u64()
        .ok_or(PageError::Protocol)? as usize;
    if index == 0 {
        return Ok(None);
    }
    history["entries"]
        .as_array()
        .and_then(|items| items.get(index - 1))
        .and_then(|entry| entry["id"].as_i64())
        .map(Some)
        .ok_or(PageError::Protocol)
}

fn root_navigation_ids(frame: &Value) -> Result<(String, String)> {
    let root = &frame["frameTree"]["frame"];
    let id = root["id"].as_str().ok_or(PageError::Protocol)?.to_owned();
    let previous = root["loaderId"].as_str().unwrap_or("").to_owned();
    Ok((id, previous))
}

fn sanitized_navigation_error(raw: &str) -> String {
    let code = raw.strip_prefix("net::ERR_").filter(|value| {
        !value.is_empty()
            && value.len() <= 80
            && value
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
    });
    code.map(|value| format!("net::ERR_{value}"))
        .unwrap_or_else(|| "Chromium rejected navigation".into())
}

fn committed_new_tab_url(value: &str) -> bool {
    matches!(
        value,
        "chrome://newtab/" | "chrome://new-tab-page/" | "chrome://new-tab-page-third-party/"
    )
}

fn snapshot_value(reply: &Value) -> Result<Value> {
    if reply.get("exceptionDetails").is_some() {
        return Err(PageError::Evaluation);
    }
    reply
        .get("result")
        .and_then(|value| value.get("value"))
        .cloned()
        .ok_or(PageError::Protocol)
}

fn navigation_error(reply: &Value) -> Option<&str> {
    reply
        .get("errorText")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn navigation_target(reply: &Value) -> Result<(&str, Option<&str>)> {
    let frame = reply
        .get("frameId")
        .and_then(Value::as_str)
        .ok_or(PageError::Protocol)?;
    Ok((frame, reply.get("loaderId").and_then(Value::as_str)))
}

fn track_document_response(
    responses: &mut std::collections::BTreeMap<String, u16>,
    event: &Event,
    frame: &str,
    previous: &str,
) -> Result<()> {
    if let Some((loader, Some(status))) = document_response(event, frame)
        && loader != previous
    {
        if responses.len() >= 32 {
            return Err(PageError::EventLoss);
        }
        responses.insert(loader.into(), status as u16);
    }
    Ok(())
}

impl PageSession {
    pub fn session_id(&self) -> &str {
        &self.id
    }
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        if !self._connection.matches(&self.cdp) {
            return Err(CdpError::Disconnected.into());
        }
        Ok(self
            .cdp
            .call_session(Some(&self.id), method, params, self.timeout)
            .await?)
    }
    pub(crate) async fn call_until(
        &self,
        method: &str,
        params: Value,
        until: Instant,
    ) -> Result<Value> {
        if !self._connection.matches(&self.cdp) {
            return Err(CdpError::Disconnected.into());
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(PageError::LoadTimeout);
        }
        Ok(self
            .cdp
            .call_session(Some(&self.id), method, params, remaining)
            .await?)
    }
    pub async fn evaluate(&self, expression: &str) -> Result<Value> {
        let reply = self
            .call(
                "Runtime.evaluate",
                json!({
                    "expression":expression,"returnByValue":true,"awaitPromise":true
                }),
            )
            .await?;
        if reply.get("exceptionDetails").is_some() {
            return Err(PageError::Evaluation);
        }
        reply
            .get("result")
            .and_then(|v| v.get("value"))
            .cloned()
            .ok_or(PageError::Protocol)
    }
    pub async fn evaluate_with(&self, function: &str, args: &Value) -> Result<Value> {
        // The script is an internal fixed function; JSON encoding keeps caller
        // strings as data, not executable JavaScript fragments.
        self.evaluate(&format!(
            "({function})({})",
            serde_json::to_string(args).map_err(|_| PageError::Input)?
        ))
        .await
    }
    async fn await_new_tab_document(&mut self, until: Instant) -> Result<bool> {
        let until = until.min(Instant::now() + Duration::from_secs(2));
        loop {
            let tree = self
                .call_until("Page.getFrameTree", json!({}), until)
                .await?;
            if tree["frameTree"]["frame"]["url"]
                .as_str()
                .is_some_and(committed_new_tab_url)
            {
                return Ok(true);
            }
            if Instant::now() + Duration::from_millis(50) >= until {
                return Ok(false);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn rejected_navigation(
        &mut self,
        error: &str,
        url: &str,
        until: Instant,
    ) -> Result<Option<u16>> {
        let error = sanitized_navigation_error(error);
        if error == "net::ERR_ABORTED"
            && matches!(url, "chrome://newtab" | "chrome://newtab/")
            && self.await_new_tab_document(until).await?
        {
            return Ok(None);
        }
        Err(PageError::Navigation(error))
    }

    pub async fn navigate(&mut self, url: &str) -> Result<Option<u16>> {
        let until = Instant::now() + self.timeout;
        self.events = self.cdp.page_events(&self.id);
        let reply = self
            .call_until("Page.navigate", json!({"url":url}), until)
            .await?;
        if let Some(error) = navigation_error(&reply) {
            return self.rejected_navigation(error, url, until).await;
        }
        let (frame, loader) = navigation_target(&reply)?;
        let Some(loader) = loader else {
            // Same-document navigation does not create a loader.
            return Ok(None);
        };
        self.wait_navigation(frame, loader, until).await
    }
    pub async fn reload(&mut self) -> Result<Option<u16>> {
        let until = Instant::now() + self.timeout;
        self.events = self.cdp.page_events(&self.id);
        let frame = self
            .call_until("Page.getFrameTree", json!({}), until)
            .await?;
        let root = &frame["frameTree"]["frame"];
        let frame_id = root["id"].as_str().ok_or(PageError::Protocol)?.to_owned();
        let previous = root["loaderId"].as_str().unwrap_or("").to_owned();
        self.call_until("Page.reload", json!({}), until).await?;
        self.wait_new_document(&frame_id, &previous, until).await
    }
    pub async fn back(&mut self) -> Result<()> {
        let until = Instant::now() + self.timeout;
        let Some(entry) = self.previous_history_entry(until).await? else {
            return Ok(());
        };
        let frame = self
            .call_until("Page.getFrameTree", json!({}), until)
            .await?;
        let (frame_id, previous) = root_navigation_ids(&frame)?;
        self.events = self.cdp.page_events(&self.id);
        self.navigate_history_entry(entry, until).await?;
        self.wait_new_document(&frame_id, &previous, until).await?;
        Ok(())
    }
    async fn next_event(&mut self, until: Instant) -> Result<Event> {
        loop {
            match timeout_at(until, self.events.recv()).await {
                Err(_) => return Err(PageError::LoadTimeout),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    return Err(PageError::EventLoss);
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => {
                    return Err(CdpError::Disconnected.into());
                }
                Ok(Ok(event)) => {
                    if event.session_id.as_deref() == Some(self.id.as_str()) {
                        return Ok(event);
                    }
                }
            }
        }
    }
    async fn wait_navigation(
        &mut self,
        frame: &str,
        loader: &str,
        until: Instant,
    ) -> Result<Option<u16>> {
        let mut status = None;
        loop {
            let event = self.next_event(until).await?;
            if let Some((observed, code)) = document_response(&event, frame)
                && observed == loader
            {
                status = code.and_then(|value| u16::try_from(value as u64).ok());
            }
            if loaded_frame(&event, frame) == Some(loader) {
                return Ok(status);
            }
        }
    }
    async fn wait_new_document(
        &mut self,
        frame: &str,
        previous: &str,
        until: Instant,
    ) -> Result<Option<u16>> {
        let mut responses = std::collections::BTreeMap::<String, u16>::new();
        loop {
            let event = self.next_event(until).await?;
            if event.method == "Page.navigatedWithinDocument" && event.params["frameId"] == frame {
                return Ok(None);
            }
            track_document_response(&mut responses, &event, frame, previous)?;
            if let Some(loader) = loaded_frame(&event, frame)
                && loader != previous
            {
                return Ok(responses.get(loader).copied());
            }
        }
    }
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.cdp.page_events(&self.id)
    }
    pub fn frame_events(&self) -> broadcast::Receiver<Event> {
        self.cdp.frame_events()
    }
    pub async fn closed(&self) {
        self.cdp.closed().await;
    }
    pub async fn selection(&self) -> Result<String> {
        // Selection is read explicitly, never from the OS clipboard.
        let result = self
            .evaluate_with(include_str!("scripts/selection.js"), &json!({}))
            .await?;
        let text = result.as_str().ok_or(PageError::Protocol)?;
        if text.chars().count() > 100_000 {
            return Err(PageError::Input);
        }
        Ok(text.into())
    }
    pub fn download_events(&self) -> broadcast::Receiver<Event> {
        self.cdp.download_events()
    }
    pub async fn frame_ids(&self) -> Result<Vec<String>> {
        let response = self.call("Page.getFrameTree", json!({})).await?;
        let mut pending = vec![&response["frameTree"]];
        let mut ids = Vec::new();
        while let Some(frame) = pending.pop() {
            if ids.len() >= 1024 {
                return Err(PageError::Protocol);
            }
            let id = frame["frame"]["id"].as_str().ok_or(PageError::Protocol)?;
            ids.push(id.to_owned());
            if let Some(children) = frame["childFrames"].as_array() {
                pending.extend(children);
            }
        }
        Ok(ids)
    }
    pub async fn screenshot(cdp: &Cdp, deadline: Duration, full_page: bool) -> Result<Vec<u8>> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let mut params =
            json!({"format":"png","fromSurface":true,"captureBeyondViewport":full_page});
        if full_page {
            let metrics = cdp
                .call("Page.getLayoutMetrics", json!({}), deadline)
                .await?;
            params["clip"] = screenshot_clip(&metrics)?;
        }
        let response = cdp.call("Page.captureScreenshot", params, deadline).await?;
        let data = response["data"].as_str().ok_or(PageError::Protocol)?;
        let bytes = STANDARD.decode(data).map_err(|_| PageError::Protocol)?;
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(PageError::Protocol);
        }
        Ok(bytes)
    }
    async fn wait_document_state(&mut self, expression: &str, until: Instant) -> Result<()> {
        loop {
            if self.evaluated_ready(expression, until).await? {
                return Ok(());
            }
            if Instant::now() + Duration::from_millis(50) >= until {
                return Err(PageError::LoadTimeout);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn current_frame_loader(&mut self, until: Instant) -> Result<(String, String)> {
        let reply = self
            .call_until("Page.getFrameTree", json!({}), until)
            .await?;
        let root = &reply["frameTree"]["frame"];
        let frame = root["id"].as_str().ok_or(PageError::Protocol)?.to_owned();
        let loader = root["loaderId"]
            .as_str()
            .ok_or(PageError::Protocol)?
            .to_owned();
        Ok((frame, loader))
    }

    async fn reset_lifecycle_events(&mut self, until: Instant) -> Result<()> {
        self.events = self.cdp.page_events(&self.id);
        self.call_until(
            "Page.setLifecycleEventsEnabled",
            json!({"enabled":false}),
            until,
        )
        .await?;
        self.call_until(
            "Page.setLifecycleEventsEnabled",
            json!({"enabled":true}),
            until,
        )
        .await?;
        Ok(())
    }

    async fn wait_network_idle(&mut self, until: Instant) -> Result<()> {
        // Only Chromium's lifecycle signal proves network quiescence.
        self.reset_lifecycle_events(until).await?;
        let (frame, loader) = self.current_frame_loader(until).await?;
        loop {
            let event = self.next_event(until).await?;
            if event.method == "Page.lifecycleEvent"
                && event.params["frameId"] == frame
                && event.params["loaderId"] == loader
                && event.params["name"] == "networkIdle"
            {
                return Ok(());
            }
        }
    }

    async fn previous_history_entry(&self, until: Instant) -> Result<Option<i64>> {
        let history = self
            .call_until("Page.getNavigationHistory", json!({}), until)
            .await?;
        prior_history_entry(&history)
    }

    async fn navigate_history_entry(&self, entry: i64, until: Instant) -> Result<()> {
        self.call_until(
            "Page.navigateToHistoryEntry",
            json!({"entryId":entry}),
            until,
        )
        .await?;
        Ok(())
    }

    async fn evaluated_ready(&self, expression: &str, until: Instant) -> Result<bool> {
        let reply = self
            .call_until(
                "Runtime.evaluate",
                json!({"expression":expression,"returnByValue":true}),
                until,
            )
            .await?;
        if reply.get("exceptionDetails").is_some() {
            return Err(PageError::Evaluation);
        }
        Ok(reply["result"]["value"] == true)
    }

    pub async fn wait(&mut self, state: &str, deadline: Duration) -> Result<()> {
        let until = Instant::now() + deadline;
        match state {
            "load" => {
                self.wait_document_state("document.readyState === 'complete'", until)
                    .await
            }
            "domcontentloaded" => {
                self.wait_document_state("document.readyState !== 'loading'", until)
                    .await
            }
            "networkidle" => self.wait_network_idle(until).await,
            _ => Err(PageError::Input),
        }
    }
    pub async fn set_viewport(&self, width: u32, height: u32) -> Result<Value> {
        if !(320..=7680).contains(&width) || !(240..=4320).contains(&height) {
            return Err(PageError::Input);
        }
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":width,"height":height,"deviceScaleFactor":0,"mobile":false}),
        )
        .await?;
        self.evaluate("({width:window.innerWidth,height:window.innerHeight})")
            .await
    }
    pub async fn snapshot(
        cdp: &Cdp,
        deadline: Duration,
        text_limit: usize,
        element_limit: usize,
    ) -> Result<Value> {
        if text_limit == 0 || element_limit == 0 {
            return Err(PageError::Input);
        }
        // Independent page socket; browser owner retains per-page lock.
        let expression = snapshot_expression(text_limit, element_limit)?;
        let reply = cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression":expression,"returnByValue":true,"awaitPromise":true
                }),
                deadline,
            )
            .await?;
        snapshot_value(&reply)
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn navigation_errors_do_not_expose_destination_or_provider_text() {
        assert_eq!(
            sanitized_navigation_error("net::ERR_CONNECTION_REFUSED"),
            "net::ERR_CONNECTION_REFUSED"
        );
        assert_eq!(
            sanitized_navigation_error("net::ERR_name_and_secret"),
            "Chromium rejected navigation"
        );
        assert_eq!(
            sanitized_navigation_error("customer token:secret"),
            "Chromium rejected navigation"
        );
        assert!(committed_new_tab_url("chrome://new-tab-page/"));
        assert!(!committed_new_tab_url("https://example.test/"));
    }

    #[test]
    fn snapshots_reject_runtime_exceptions_and_missing_values() {
        assert!(matches!(
            snapshot_value(&json!({"exceptionDetails":{"text":"sensitive"}})),
            Err(PageError::Evaluation)
        ));
        let reply = json!({"result":{"value":{"text":"visible"}}});
        assert_eq!(snapshot_value(&reply).unwrap()["text"], "visible");
        assert!(matches!(
            snapshot_value(&json!({"result":{}})),
            Err(PageError::Protocol)
        ));
    }

    #[test]
    fn screenshot_clip_requires_bounded_positive_geometry() {
        let good = json!({"cssContentSize":{"x":0,"y":1,"width":900,"height":600}});
        assert_eq!(screenshot_clip(&good).unwrap()["width"], 900.);
        let invalid = json!({"cssContentSize":{"width":900,"height":0}});
        assert!(matches!(
            screenshot_clip(&invalid),
            Err(PageError::Protocol)
        ));
        let excessive = json!({"cssContentSize":{"width":32768,"height":32768}});
        assert!(matches!(screenshot_clip(&excessive), Err(PageError::Input)));
    }
}
