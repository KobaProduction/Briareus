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
impl PageConnection {
    pub async fn attach(cdp: Cdp, target_id: String, deadline: Duration) -> Result<Arc<Self>> {
        tokio::spawn(async move {
            // The transport owns late attachment cleanup. A renderer-local
            // timeout must not tear down the browser-wide connection.
            let mut target_events = cdp.target_events();
            let id = cdp.attach(&target_id, deadline).await?;
            let connection = Arc::new(Self {
                cdp,
                id,
                timeout: deadline,
                operation: Arc::new(Mutex::new(())),
                target_gone: AtomicBool::new(false),
                session_lost: AtomicBool::new(false),
                monitor: CancellationToken::new(),
                monitored: Arc::new(AtomicBool::new(false)),
                monitor_started: AtomicBool::new(false),
            });
            let weak = Arc::downgrade(&connection);
            let cdp = connection.cdp.clone();
            let cancel = connection.monitor.clone();
            let session_id = connection.id.clone();
            tokio::spawn(async move {
                loop {
                    let event = tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = cdp.closed() => break,
                        event = target_events.recv() => event,
                    };
                    let lost = match event {
                        Ok(e) => match e.method.as_str() {
                            "Target.detachedFromTarget" => e.params["sessionId"] == session_id,
                            "Target.targetDestroyed" | "Target.targetCrashed" => {
                                e.params["targetId"] == target_id
                            }
                            "Inspector.detached" | "Inspector.targetCrashed" => {
                                e.session_id.as_deref() == Some(session_id.as_str())
                            }
                            _ => false,
                        },
                        // A missing lifecycle signal makes this attachment
                        // uncertain; invalidate only the local page session.
                        Err(_) => true,
                    };
                    if lost {
                        if let Some(page) = weak.upgrade() {
                            page.session_lost.store(true, Ordering::Release);
                            page.monitored.store(false, Ordering::Release);
                            page.monitor.cancel();
                        }
                        break;
                    }
                }
            });
            let session = connection.operation().await;
            session.call("Page.enable", json!({})).await?;
            session.call("Network.enable", json!({})).await?;
            session
                .call("Page.setLifecycleEventsEnabled", json!({"enabled":true}))
                .await?;
            drop(session);
            Ok(connection)
        })
        .await
        .map_err(|_| PageError::Worker)?
    }
    /// Track trusted user interaction without exposing page contents.
    /// A failed or lagged observer must never allow an idle close.
    pub async fn monitor_activity(&self, tabs: Tabs, target: String) -> Result<()> {
        if self.monitor_started.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let binding = format!("__briareusActivity_{}", uuid::Uuid::new_v4().simple());
        let mut events = self.cdp.events();
        let name = json!(binding);
        let source = format!(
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
            name
        );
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
        self.cdp
            .call_session(
                Some(&self.id),
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source":source,"worldName":binding,"runImmediately":true}),
                self.timeout,
            )
            .await?;
        let cdp = self.cdp.clone();
        let id = self.id.clone();
        let cancel = self.monitor.clone();
        let monitored = self.monitored.clone();
        monitored.store(true, Ordering::Release);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _=cancel.cancelled()=>break,
                    _=cdp.closed()=>break,
                    event=events.recv()=>match event {
                        Ok(e) if e.session_id.as_deref()==Some(&id) &&
                            (e.method=="Runtime.bindingCalled" && e.params["name"]==binding ||
                             e.method=="Page.frameNavigated") => tabs.touch(&target),
                        Ok(_)=>{},
                        Err(_)=>break,
                    }
                }
            }
            monitored.store(false, Ordering::Release);
            tabs.touch(&target);
        });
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
            events: self.cdp.events(),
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
    pub async fn navigate(&mut self, url: &str) -> Result<Option<u16>> {
        let until = Instant::now() + self.timeout;
        self.events = self.cdp.events();
        let reply = self
            .call_until("Page.navigate", json!({"url":url}), until)
            .await?;
        if let Some(error) = reply
            .get("errorText")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            // Retain only Chromium's bounded net error identifier, never
            // provider text that might contain the navigated URL or secrets.
            let code = error.strip_prefix("net::ERR_").filter(|s| {
                s.len() <= 80
                    && !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            });
            let error = code
                .map(|s| format!("net::ERR_{s}"))
                .unwrap_or_else(|| "Chromium rejected navigation".into());
            if error == "net::ERR_ABORTED" && matches!(url, "chrome://newtab" | "chrome://newtab/")
            {
                // Chromium can replace its internal New Tab document while
                // aborting the provisional navigation. Require the committed
                // NTP document; an ordinary aborted URL is still an error.
                let check_until = until.min(Instant::now() + Duration::from_secs(2));
                loop {
                    let tree = self
                        .call_until("Page.getFrameTree", json!({}), check_until)
                        .await?;
                    if tree["frameTree"]["frame"]["url"].as_str().is_some_and(|s| {
                        matches!(
                            s,
                            "chrome://newtab/"
                                | "chrome://new-tab-page/"
                                | "chrome://new-tab-page-third-party/"
                        )
                    }) {
                        return Ok(None);
                    }
                    if Instant::now() + Duration::from_millis(50) >= check_until {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            return Err(PageError::Navigation(error));
        }
        let frame = reply
            .get("frameId")
            .and_then(Value::as_str)
            .ok_or(PageError::Protocol)?;
        let Some(loader) = reply.get("loaderId").and_then(Value::as_str) else {
            // Same-document navigation does not create a loader.
            return Ok(None);
        };
        self.wait_navigation(frame, loader, until).await
    }
    pub async fn reload(&mut self) -> Result<Option<u16>> {
        let until = Instant::now() + self.timeout;
        self.events = self.cdp.events();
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
        let history = self
            .call_until("Page.getNavigationHistory", json!({}), until)
            .await?;
        let index = history["currentIndex"]
            .as_u64()
            .ok_or(PageError::Protocol)? as usize;
        if index == 0 {
            return Ok(());
        }
        let entry = history["entries"]
            .as_array()
            .and_then(|a| a.get(index - 1))
            .and_then(|e| e["id"].as_i64())
            .ok_or(PageError::Protocol)?;
        let frame = self
            .call_until("Page.getFrameTree", json!({}), until)
            .await?;
        let root = &frame["frameTree"]["frame"];
        let frame_id = root["id"].as_str().ok_or(PageError::Protocol)?.to_owned();
        let previous = root["loaderId"].as_str().unwrap_or("").to_owned();
        self.events = self.cdp.events();
        self.call_until(
            "Page.navigateToHistoryEntry",
            json!({"entryId":entry}),
            until,
        )
        .await?;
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
            let p = &*event.params;
            if event.method == "Network.responseReceived"
                && p["frameId"] == frame
                && p["loaderId"] == loader
                && p["type"] == "Document"
            {
                status = p["response"]["status"]
                    .as_f64()
                    .and_then(|v| u16::try_from(v as u64).ok());
            }
            if event.method == "Page.lifecycleEvent"
                && p["frameId"] == frame
                && p["loaderId"] == loader
                && p["name"] == "DOMContentLoaded"
            {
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
        // Unlike Page.navigate, reload/history navigation returns no loader ID.
        // Track the first committed document response and its load event.
        let mut responses = std::collections::BTreeMap::<String, u16>::new();
        loop {
            let event = self.next_event(until).await?;
            let p = &*event.params;
            if event.method == "Page.navigatedWithinDocument" && p["frameId"] == frame {
                return Ok(None);
            }
            if event.method == "Network.responseReceived"
                && p["frameId"] == frame
                && p["type"] == "Document"
                && let (Some(loader), Some(status)) =
                    (p["loaderId"].as_str(), p["response"]["status"].as_f64())
                && loader != previous
            {
                if responses.len() >= 32 {
                    return Err(PageError::EventLoss);
                }
                responses.insert(loader.into(), status as u16);
            }
            if event.method == "Page.lifecycleEvent"
                && p["frameId"] == frame
                && p["name"] == "DOMContentLoaded"
                && let Some(loader) = p["loaderId"].as_str()
                && loader != previous
            {
                return Ok(responses.get(loader).copied());
            }
        }
    }
    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.cdp.events()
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
        let root = &response["frameTree"];
        let mut pending = vec![root];
        let mut ids = Vec::new();
        while let Some(frame) = pending.pop() {
            if ids.len() >= 1024 {
                return Err(PageError::Protocol);
            }
            ids.push(
                frame["frame"]["id"]
                    .as_str()
                    .ok_or(PageError::Protocol)?
                    .to_owned(),
            );
            if let Some(children) = frame["childFrames"].as_array() {
                pending.extend(children);
            }
        }
        Ok(ids)
    }
    pub async fn screenshot(cdp: &Cdp, deadline: Duration, full_page: bool) -> Result<Vec<u8>> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        // A screenshot owns an independent page CDP connection. The shared
        // browser control socket also carries target inventory, downloads and
        // other sessions; large image replies must not contend with it.
        let mut params =
            json!({"format":"png","fromSurface":true,"captureBeyondViewport":full_page});
        if full_page {
            let metrics = cdp
                .call("Page.getLayoutMetrics", json!({}), deadline)
                .await?;
            let content = &metrics["cssContentSize"];
            let width = content["width"]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0. && *v <= 32768.)
                .ok_or(PageError::Protocol)?;
            let height = content["height"]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0. && *v <= 32768.)
                .ok_or(PageError::Protocol)?;
            if width * height > 100_000_000. {
                return Err(PageError::Input);
            }
            params["clip"] = json!({"x":content["x"].as_f64().unwrap_or(0.),"y":content["y"].as_f64().unwrap_or(0.),"width":width,"height":height,"scale":1});
        }
        let response = cdp.call("Page.captureScreenshot", params, deadline).await?;
        let data = response["data"].as_str().ok_or(PageError::Protocol)?;
        let bytes = STANDARD.decode(data).map_err(|_| PageError::Protocol)?;
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(PageError::Protocol);
        }
        Ok(bytes)
    }
    pub async fn wait(&mut self, state: &str, deadline: Duration) -> Result<()> {
        let until = Instant::now() + deadline;
        match state {
            "load" | "domcontentloaded" => {
                let expected = if state == "load" {
                    "document.readyState === 'complete'"
                } else {
                    "document.readyState !== 'loading'"
                };
                loop {
                    let reply = self
                        .call_until(
                            "Runtime.evaluate",
                            json!({"expression":expected,"returnByValue":true}),
                            until,
                        )
                        .await?;
                    if reply.get("exceptionDetails").is_some() {
                        return Err(PageError::Evaluation);
                    }
                    if reply["result"]["value"] == true {
                        return Ok(());
                    }
                    if Instant::now() + Duration::from_millis(50) >= until {
                        return Err(PageError::LoadTimeout);
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            "networkidle" => {
                // Chromium's lifecycle event is emitted after network
                // quiescence. Request the current lifecycle snapshot rather
                // than falsely treating document.readyState as network idle.
                self.events = self.cdp.events();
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
                let frames = self
                    .call_until("Page.getFrameTree", json!({}), until)
                    .await?;
                let frame = frames["frameTree"]["frame"]["id"]
                    .as_str()
                    .ok_or(PageError::Protocol)?;
                let loader = frames["frameTree"]["frame"]["loaderId"]
                    .as_str()
                    .ok_or(PageError::Protocol)?;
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
        // Snapshot operates on an independent page CDP socket while the Browser
        // owner keeps its existing per-page activity/operation guard. This
        // prevents large DOM replies or busy shared sessions from interfering
        // with browser inventory, screencast and other independent targets.
        let expression = format!(
            "({})({})",
            include_str!("scripts/snapshot.js"),
            serde_json::to_string(&json!({
                "textLimit": text_limit,
                "elementLimit": element_limit,
            }))
            .map_err(|_| PageError::Input)?
        );
        let reply = cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
                deadline,
            )
            .await?;
        if reply.get("exceptionDetails").is_some() {
            return Err(PageError::Evaluation);
        }
        reply
            .get("result")
            .and_then(|value| value.get("value"))
            .cloned()
            .ok_or(PageError::Protocol)
    }
}
