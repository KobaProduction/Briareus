//! Translate the stable Briareus browser contract to an existing Playwright MCP.
//! Its tab indices are not stable target IDs. Handles represent a verified
//! ordered inventory, never raw indices. All operations run under External's
//! existing upstream operation lock. A manual browser change outside this
//! client is not an atomic transaction; ambiguous/stale inventories fail closed.
use super::{Empty, Fill, Open, Page, Press, Ref, Screenshot, Select, Snapshot, arguments};
use crate::{
    external::{External, ExternalError},
    files::Workspace,
    settings::Settings,
};
use base64::Engine;
use rmcp::model::{CallToolRequestParams, CallToolResult, Tool};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const PAGE_PREFIX: &str = "ext_";
const REF_PREFIX: &str = "xref_";
const MAX_TABS: usize = 256;
const MAX_REPLY: usize = 2 * 1024 * 1024;
const MAX_PNG: usize = 32 * 1024 * 1024;

pub(super) fn external_page(id: &str) -> bool {
    id.starts_with(PAGE_PREFIX)
}

// Native-only operations have no truthful equivalent in the upstream API.
// The capability list is derived from the connected provider's real catalog.
const COMMON: &[(&str, &[&str])] = &[
    ("browser_pages", &["browser_tabs"]),
    ("browser_open", &["browser_tabs", "browser_navigate"]),
    ("browser_snapshot", &["browser_tabs", "browser_snapshot"]),
    ("browser_click", &["browser_tabs", "browser_click"]),
    ("browser_fill", &["browser_tabs", "browser_type"]),
    (
        "browser_press",
        &["browser_tabs", "browser_evaluate", "browser_press_key"],
    ),
    (
        "browser_select_option",
        &["browser_tabs", "browser_select_option"],
    ),
    ("browser_back", &["browser_tabs", "browser_navigate_back"]),
    ("browser_close_page", &["browser_tabs"]),
    (
        "browser_screenshot",
        &["browser_tabs", "browser_take_screenshot"],
    ),
];

// Explicit genuinely provider-specific operations. Never use unsafe code as
// an implementation of a common tool. Local workspace paths are never sent
// to the remote machine as if they were its files.
const ADVANCED: &[(&str, &str)] = &[
    ("evaluate", "browser_evaluate"),
    ("find", "browser_find"),
    ("hover", "browser_hover"),
    ("drag", "browser_drag"),
    ("fill_form", "browser_fill_form"),
    ("handle_dialog", "browser_handle_dialog"),
    ("emulate_media", "browser_emulate_media"),
    ("console_messages", "browser_console_messages"),
    ("network_requests", "browser_network_requests"),
    ("network_request", "browser_network_request"),
    ("remote_file_upload", "browser_file_upload"),
    ("drop", "browser_drop"),
    ("resize_window", "browser_resize"),
    ("remote_screenshot", "browser_take_screenshot"),
    ("wait_for", "browser_wait_for"),
    ("run_code_unsafe", "browser_run_code_unsafe"),
];

pub(crate) fn supports(tools: &[Tool], name: &str, args: &Value) -> bool {
    let names: BTreeSet<_> = tools
        .iter()
        .filter_map(|t| t.name.strip_prefix("external_"))
        .collect();
    if name == "browser_capability" {
        return names.contains("browser_tabs")
            && args
                .get("operation")
                .and_then(Value::as_str)
                .is_some_and(|op| {
                    ADVANCED
                        .iter()
                        .any(|(key, method)| *key == op && names.contains(method))
                });
    }
    COMMON
        .iter()
        .any(|(key, needs)| *key == name && needs.iter().all(|n| names.contains(n)))
}

pub(crate) fn capabilities(tools: &[Tool]) -> Value {
    let names: BTreeMap<_, _> = tools
        .iter()
        .filter_map(|t| t.name.strip_prefix("external_").map(|n| (n, t)))
        .collect();
    let common = COMMON
        .iter()
        .filter(|(_, needs)| needs.iter().all(|n| names.contains_key(n)))
        .map(|(name, _)| *name)
        .collect::<Vec<_>>();
    let advanced = if names.contains_key("browser_tabs") {
        ADVANCED
            .iter()
            .filter_map(|(op, name)| {
                names.get(name).map(|t| {
                    json!({"operation":op,"input_schema":t.input_schema,
                "unsafe":*op=="run_code_unsafe"})
                })
            })
            .collect::<Vec<_>>()
    } else {
        vec![]
    };
    json!({"common":common,"advanced":advanced,
    "limitations":{
        "page_ids":"verified Hand navigation keeps tab handles; external title/URL changes rotate handles",
        "references":"latest External snapshot only; refresh after actions or another snapshot",
        "screenshot":"requires inline PNG from upstream; remote_screenshot saves remotely",
        "workspace_upload_download":false,
        "native_process_controls":false,
        "native_load_state_wait":false,
        "native_viewport_override":false
    }})
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Tab {
    index: usize,
    title: String,
    url: String,
    current: bool,
}
impl Tab {
    fn same(&self, other: &Self) -> bool {
        self.index == other.index && self.title == other.title && self.url == other.url
    }
    fn identity(&self, other: &Self) -> bool {
        self.title == other.title && self.url == other.url
    }
}
#[derive(Clone)]
struct PageHandle {
    id: String,
    tab: Tab,
}
impl PageHandle {
    fn summary(&self, addressable: bool) -> Value {
        json!({"page_id":self.id,"title":self.tab.title,"url":self.tab.url,
            "current":self.tab.current,"addressable":addressable})
    }
}
#[derive(Clone)]
struct Reference {
    page: String,
    upstream: String,
}

#[derive(Default)]
pub(crate) struct Adapter {
    pages: Vec<PageHandle>,
    refs: BTreeMap<String, Reference>,
}
enum AdapterFailure {
    Contract(ExternalError),
    Upstream(CallToolResult),
}
impl From<ExternalError> for AdapterFailure {
    fn from(error: ExternalError) -> Self {
        Self::Contract(error)
    }
}
type Result<T> = std::result::Result<T, AdapterFailure>;

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T> {
    arguments(v).map_err(|_| ExternalError::Invalid.into())
}
fn object(reply: &CallToolResult) -> Result<String> {
    let mut text = String::new();
    for block in &reply.content {
        if let Some(part) = block.as_text() {
            if text.len().saturating_add(part.text.len()) > MAX_REPLY {
                return Err(ExternalError::InvalidReply.into());
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&part.text);
        }
    }
    Ok(text)
}
struct AxRef<'a> {
    start: usize,
    end: usize,
    raw: &'a str,
    role: &'a str,
    name: String,
    disabled: bool,
}
fn ax_ref(line: &str) -> Option<AxRef<'_>> {
    let trimmed = line.trim_start();
    let node = trimmed.strip_prefix("- ")?;
    let offset = line.len() - node.len();
    let role_end = node
        .find(|c: char| c.is_whitespace() || c == ':')
        .unwrap_or(node.len());
    let role = &node[..role_end];
    if role.is_empty() || !role.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let bytes = node.as_bytes();
    let mut at = role_end;
    let mut name = String::new();
    let mut found = None;
    let mut disabled = false;
    while at < bytes.len() {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if at == bytes.len() || bytes[at] == b':' {
            break;
        }
        match bytes[at] {
            b'"' => {
                let begin = at;
                at += 1;
                let mut escaped = false;
                while at < bytes.len() {
                    let b = bytes[at];
                    at += 1;
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        break;
                    }
                }
                if bytes.get(at.saturating_sub(1)) != Some(&b'"') {
                    return None;
                }
                name = serde_json::from_str(&node[begin..at]).ok()?;
            }
            b'[' => {
                let begin = at;
                let end = node[at..].find(']')? + at + 1;
                let marker = &node[at + 1..end - 1];
                if let Some(raw) = marker.strip_prefix("ref=") {
                    if found.is_some()
                        || raw.len() < 2
                        || raw.len() > 64
                        || !raw.starts_with('e')
                        || !raw[1..].bytes().all(|b| b.is_ascii_digit())
                    {
                        return None;
                    }
                    found = Some((offset + begin, offset + end, raw));
                } else if marker == "disabled" {
                    disabled = true;
                }
                at = end;
            }
            _ => return None,
        }
    }
    let (start, end, raw) = found?;
    Some(AxRef {
        start,
        end,
        raw,
        role,
        name,
        disabled,
    })
}

fn parse_tabs(reply: &CallToolResult) -> Result<Vec<Tab>> {
    let text = object(reply)?;
    // The official browser_tabs reply has a Result section. For new/select
    // it may also contain a duplicate Open tabs section. Only use Result.
    let section = text
        .split_once("### Result\n")
        .map(|(_, rest)| rest)
        .ok_or(ExternalError::InvalidReply)?;
    let section = section.split("\n### ").next().unwrap_or(section).trim();
    if matches!(section, "No open tabs." | "No open tabs" | "(no open tabs)") {
        return Ok(vec![]);
    }
    let mut tabs = Vec::new();
    for line in section.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (index, rest) = line
            .strip_prefix("- ")
            .and_then(|v| v.split_once(": "))
            .ok_or(ExternalError::InvalidReply)?;
        let index = index
            .parse::<usize>()
            .map_err(|_| ExternalError::InvalidReply)?;
        let (current, rest) = rest
            .strip_prefix("(current) ")
            .map_or((false, rest), |s| (true, s));
        let (title, url) = rest
            .strip_prefix('[')
            .and_then(|s| s.rsplit_once("]("))
            .and_then(|(t, u)| u.strip_suffix(')').map(|u| (t, u)))
            .ok_or(ExternalError::InvalidReply)?;
        if index != tabs.len() || tabs.len() >= MAX_TABS || url::Url::parse(url).is_err() {
            return Err(ExternalError::InvalidReply.into());
        }
        tabs.push(Tab {
            index,
            title: title.into(),
            url: url.into(),
            current,
        });
    }
    if tabs.is_empty() || tabs.iter().filter(|t| t.current).count() != 1 {
        return Err(ExternalError::InvalidReply.into());
    }
    Ok(tabs)
}
async fn rpc(external: &External, name: &str, args: Value) -> Result<CallToolResult> {
    let request = CallToolRequestParams::new(format!("external_{name}"))
        .with_arguments(args.as_object().cloned().ok_or(ExternalError::Invalid)?);
    let response = external.call_locked(request).await?;
    if response.is_error == Some(true) {
        return Err(AdapterFailure::Upstream(response));
    }
    Ok(response)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Advanced {
    page_id: String,
    operation: String,
    #[serde(default = "empty_object")]
    arguments: Value,
}
fn empty_object() -> Value {
    json!({})
}

impl Adapter {
    pub(crate) fn invalidate_references(&mut self) {
        self.refs.clear();
    }

    fn reconcile(&mut self, tabs: Vec<Tab>) {
        let unchanged = tabs.len() == self.pages.len()
            && tabs.iter().zip(&self.pages).all(|(a, b)| a.same(&b.tab));
        if unchanged {
            for (p, t) in self.pages.iter_mut().zip(tabs) {
                p.tab.current = t.current;
            }
            return;
        }

        // Upstream exposes positional indices, not stable tab IDs. A changed
        // neighbor must not invalidate every other agent-owned page handle.
        // Reuse a handle only for an identity unique in BOTH inventories;
        // duplicate title/URL pairs are deliberately unaddressable.
        self.refs.clear();
        let previous = std::mem::take(&mut self.pages);
        self.pages = tabs
            .iter()
            .map(|tab| {
                let old_matches = previous
                    .iter()
                    .filter(|page| page.tab.identity(tab))
                    .count();
                let new_matches = tabs.iter().filter(|other| other.identity(tab)).count();
                let id = if old_matches == 1 && new_matches == 1 {
                    previous
                        .iter()
                        .find(|page| page.tab.identity(tab))
                        .map(|page| page.id.clone())
                } else {
                    None
                }
                .unwrap_or_else(|| format!("{PAGE_PREFIX}{}", Uuid::new_v4().simple()));
                PageHandle {
                    id,
                    tab: tab.clone(),
                }
            })
            .collect();
    }
    fn addressable(&self, tab: &Tab) -> bool {
        self.pages.iter().filter(|p| p.tab.identity(tab)).count() == 1
    }
    fn list(&self) -> Value {
        json!({"count":self.pages.len(),"pages":self.pages.iter()
            .map(|p|p.summary(self.addressable(&p.tab))).collect::<Vec<_>>()})
    }
    fn lookup(&self, id: &str) -> Result<PageHandle> {
        self.pages
            .iter()
            .find(|p| p.id == id && self.addressable(&p.tab))
            .cloned()
            .ok_or_else(|| ExternalError::StaleTarget.into())
    }
    async fn refresh(&mut self, external: &External) -> Result<()> {
        let reply = rpc(external, "browser_tabs", json!({"action":"list"})).await?;
        let tabs = parse_tabs(&reply)?;
        self.reconcile(tabs);
        Ok(())
    }
    async fn select(&mut self, external: &External, id: &str) -> Result<PageHandle> {
        self.refresh(external).await?;
        let page = self.lookup(id)?;
        // Explicit selection is required even if Playwright's logical current
        // tab matches: the renderer may be hidden and fail click actionability.
        let reply = rpc(
            external,
            "browser_tabs",
            json!({"action":"select","index":page.tab.index}),
        )
        .await?;
        self.reconcile(parse_tabs(&reply)?);
        let page = self.lookup(id)?;
        if !page.tab.current {
            return Err(ExternalError::StaleTarget.into());
        }
        Ok(page)
    }
    fn reference(&self, page: &str, reference: &str) -> Result<String> {
        self.refs
            .get(reference)
            .filter(|r| r.page == page)
            .map(|r| r.upstream.clone())
            .ok_or_else(|| ExternalError::StaleTarget.into())
    }
    fn invalidate(&mut self, page: &str) {
        self.refs.retain(|_, r| r.page != page);
    }
    fn identities(&self) -> Vec<Tab> {
        self.pages.iter().map(|p| p.tab.clone()).collect()
    }
    fn same_other_tabs(&self, before: &[Tab], index: usize) -> bool {
        self.pages.len() == before.len()
            && self
                .pages
                .iter()
                .zip(before)
                .enumerate()
                .all(|(i, (p, b))| i == index || p.tab.same(b))
    }
    async fn after(
        &mut self,
        external: &External,
        before: &[Tab],
        index: usize,
        original_id: &str,
    ) -> Result<Value> {
        // Upstream exposes positional indices, not physical tab IDs.
        // Preserve the authorized handle only for an action we ourselves
        // dispatched, after proving every other tab is unchanged and that
        // the selected result is uniquely addressable. An out-of-band
        // navigation still receives a new handle from reconcile().
        self.refresh(external)
            .await
            .map_err(|_| ExternalError::OutcomeUnverified)?;
        if !self.same_other_tabs(before, index) {
            return Err(ExternalError::OutcomeUnverified.into());
        }
        if !self
            .pages
            .get(index)
            .is_some_and(|p| p.tab.current && self.addressable(&p.tab))
        {
            return Err(ExternalError::OutcomeUnverified.into());
        }
        if self
            .pages
            .iter()
            .any(|other| other.id == original_id && other.tab.index != index)
        {
            // The original identity was assigned to a different tab.
            // Never steal its handle or relax a tab-specific permission.
            return Err(ExternalError::OutcomeUnverified.into());
        }
        let page = self
            .pages
            .get_mut(index)
            .ok_or(ExternalError::OutcomeUnverified)?;
        page.id = original_id.to_owned();
        Ok(page.summary(true))
    }
    async fn open(&mut self, external: &External, args: Open) -> Result<Value> {
        // Match native navigation safety rather than passing arbitrary schemes.
        // The existing native URL validator is the authority for this contract.
        let url =
            super::super::browser::navigation_url(&args.url).map_err(|_| ExternalError::Invalid)?;
        if !args.page_id.is_empty() {
            if args.new_tab {
                return Err(ExternalError::Invalid.into());
            }
            let page = self.select(external, &args.page_id).await?;
            let before = self.identities();
            self.invalidate(&page.id);
            rpc(external, "browser_navigate", json!({"url":url})).await?;
            return self
                .after(external, &before, page.tab.index, &page.id)
                .await;
        }
        self.refresh(external).await?;
        // Never create another Chrome tab just because the caller omitted a
        // page handle. Explicit new_tab is required when the approved group
        // already has a usable page.
        if !self.pages.is_empty() && !args.new_tab {
            return Err(ExternalError::NewTabConfirmationRequired.into());
        }
        let before = self.identities();
        let reply = rpc(external, "browser_tabs", json!({"action":"new","url":url})).await?;
        let tabs = parse_tabs(&reply).map_err(|_| ExternalError::OutcomeUnverified)?;
        self.reconcile(tabs);
        self.refresh(external)
            .await
            .map_err(|_| ExternalError::OutcomeUnverified)?;
        if self.pages.len() != before.len() + 1 {
            return Err(ExternalError::OutcomeUnverified.into());
        }
        let p = self
            .pages
            .iter()
            .find(|p| p.tab.current)
            .ok_or(ExternalError::OutcomeUnverified)?;
        let remaining = self.pages.iter().filter(|v| v.id != p.id).map(|v| &v.tab);
        if !remaining.zip(&before).all(|(a, b)| a.identity(b)) || !self.addressable(&p.tab) {
            return Err(ExternalError::OutcomeUnverified.into());
        }
        Ok(p.summary(true))
    }
    fn normalize_snapshot(
        &mut self,
        page: &PageHandle,
        reply: &CallToolResult,
        text_limit: usize,
        element_limit: usize,
    ) -> Result<Value> {
        let text = object(reply)?;
        let snapshot = text
            .split_once("### Snapshot\n")
            .map(|(_, v)| v)
            .and_then(|v| v.strip_prefix("```yaml\n"))
            .and_then(|v| v.split_once("\n```").map(|(v, _)| v))
            .ok_or(ExternalError::InvalidReply)?;
        // A shared upstream has one current selection. Retain only the
        // latest bounded normalized snapshot, not an unbounded page-ref cache.
        self.refs.clear();
        let mut elements = Vec::new();
        let mut normalized = String::new();
        let mut remaining = text_limit;
        let mut truncated = false;
        let mut seen = BTreeSet::new();
        for line in snapshot.lines() {
            let node = ax_ref(line);
            let mut element = None;
            let output = if let Some(n) = node {
                if !seen.insert(n.raw.to_owned()) {
                    self.refs.clear();
                    return Err(ExternalError::InvalidReply.into());
                }
                if elements.len() < element_limit {
                    let id = format!("{REF_PREFIX}{}", Uuid::new_v4().simple());
                    let output = format!("{}[ref={id}]{}", &line[..n.start], &line[n.end..]);
                    element = Some((id, n));
                    output
                } else {
                    format!("{}{}", &line[..n.start], &line[n.end..])
                }
            } else {
                line.to_owned()
            };
            let size = output.chars().count() + 1;
            if size > remaining {
                // Don't issue a ref for an element outside the delivered text.
                normalized.extend(output.chars().take(remaining));
                truncated = true;
                break;
            }
            if let Some((id, n)) = element {
                self.refs.insert(
                    id.clone(),
                    Reference {
                        page: page.id.clone(),
                        upstream: n.raw.into(),
                    },
                );
                elements.push(json!({"ref":id,"role":n.role,"name":n.name,"disabled":n.disabled}));
            }
            remaining -= size;
            normalized.push_str(&output);
            normalized.push('\n');
        }
        let mut result = page.summary(true);
        result["text"] = json!(normalized);
        result["text_truncated"] = json!(truncated);
        result["element_count"] = json!(elements.len());
        result["elements"] = json!(elements);
        result["snapshot_format"] = json!("accessibility");
        Ok(result)
    }
    async fn screenshot(
        &mut self,
        external: &External,
        args: Screenshot,
        settings: &Settings,
    ) -> Result<Value> {
        let store = Workspace::new(&settings.workspace).map_err(|_| ExternalError::Workspace)?;
        store
            .destination(&args.workspace_path, args.overwrite)
            .map_err(|_| ExternalError::Workspace)?;
        let page = self.select(external, &args.page_id).await?;
        let before = self.identities();
        let reply = rpc(
            external,
            "browser_take_screenshot",
            json!({"type":"png","scale":"css","fullPage":args.full_page}),
        )
        .await?;
        self.after(external, &before, page.tab.index, &page.id)
            .await?;
        let image = reply
            .content
            .iter()
            .find_map(|b| b.as_image())
            .ok_or(ExternalError::RemoteScreenshot)?;
        if image.mime_type != "image/png" || image.data.len() > MAX_PNG.div_ceil(3) * 4 {
            return Err(ExternalError::RemoteScreenshot.into());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&image.data)
            .map_err(|_| ExternalError::InvalidReply)?;
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.len() > MAX_PNG {
            return Err(ExternalError::InvalidReply.into());
        }
        tokio::task::spawn_blocking(move || {
            store.publish(
                &args.workspace_path,
                bytes.as_slice(),
                args.overwrite,
                MAX_PNG as u64,
            )
        })
        .await
        .map_err(|_| ExternalError::Workspace)?
        .map_err(|_| ExternalError::Workspace.into())
    }
    // Translate references in explicitly selected provider-specific methods.
    // A selector must be explicitly prefixed; never mistake an old AX/native
    // ref for an upstream selector.
    fn remap_targets(&self, page: &str, args: &mut Value) -> Result<()> {
        match args {
            Value::Object(map) => {
                for (key, value) in map {
                    if matches!(key.as_str(), "target" | "startTarget" | "endTarget") {
                        let v = value.as_str().ok_or(ExternalError::Invalid)?;
                        let target = if let Some(selector) = v.strip_prefix("selector:") {
                            if selector.trim().is_empty() {
                                return Err(ExternalError::Invalid.into());
                            }
                            selector.to_owned()
                        } else {
                            self.reference(page, v)?
                        };
                        *value = json!(target);
                    } else {
                        self.remap_targets(page, value)?;
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    self.remap_targets(page, value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    async fn dispatch_inner(
        &mut self,
        external: &External,
        name: &str,
        args: Value,
        settings: &Settings,
    ) -> Result<CallToolResult> {
        if name == "browser_pages" {
            let _: Empty = parse(args)?;
            self.refresh(external).await?;
            return Ok(CallToolResult::structured(self.list()));
        }
        if name == "browser_open" {
            return Ok(CallToolResult::structured(
                self.open(external, parse(args)?).await?,
            ));
        }
        if name == "browser_screenshot" {
            return Ok(CallToolResult::structured(
                self.screenshot(external, parse(args)?, settings).await?,
            ));
        }
        if name == "browser_capability" {
            let mut a: Advanced = parse(args)?;
            let method = ADVANCED
                .iter()
                .find_map(|(op, n)| (*op == a.operation).then_some(*n))
                .ok_or(ExternalError::Unsupported)?;
            if !a.arguments.is_object() {
                return Err(ExternalError::Invalid.into());
            }
            let page = self.select(external, &a.page_id).await?;
            self.remap_targets(&page.id, &mut a.arguments)?;
            self.invalidate(&page.id);
            let result = rpc(external, method, a.arguments).await?;
            // Provider-specific output remains the provider's actual result.
            // Next ordinary operation verifies the inventory again.
            return Ok(result);
        }
        if name == "browser_snapshot" {
            let a: Snapshot = parse(args)?;
            let text_limit = a
                .max_text_chars
                .unwrap_or(settings.max_snapshot_text_chars)
                .min(settings.max_snapshot_text_chars);
            let element_limit = a
                .max_elements
                .unwrap_or(settings.max_snapshot_elements)
                .min(settings.max_snapshot_elements);
            if text_limit == 0 || element_limit == 0 {
                return Err(ExternalError::Invalid.into());
            }
            let page = self.select(external, &a.page_id).await?;
            let reply = rpc(external, "browser_snapshot", json!({})).await?;
            self.refresh(external).await?;
            let page = self.lookup(&page.id)?;
            if !page.tab.current {
                return Err(ExternalError::StaleTarget.into());
            }
            return Ok(CallToolResult::structured(self.normalize_snapshot(
                &page,
                &reply,
                text_limit,
                element_limit,
            )?));
        }
        if name == "browser_close_page" {
            let a: Page = parse(args)?;
            let page = self.select(external, &a.page_id).await?;
            let before = self.identities();
            self.invalidate(&page.id);
            rpc(
                external,
                "browser_tabs",
                json!({"action":"close","index":page.tab.index}),
            )
            .await?;
            self.refresh(external)
                .await
                .map_err(|_| ExternalError::OutcomeUnverified)?;
            let expected = before
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != page.tab.index)
                .map(|(_, t)| t);
            if self.pages.len() + 1 != before.len()
                || !self
                    .pages
                    .iter()
                    .zip(expected)
                    .all(|(p, b)| p.tab.identity(b))
            {
                return Err(ExternalError::OutcomeUnverified.into());
            }
            return Ok(CallToolResult::structured(
                json!({"page_id":page.id,"closed":true}),
            ));
        }
        enum Action {
            Click(Ref),
            Fill(Fill),
            Press(Press),
            Select(Select),
            Back(Page),
        }
        let action = match name {
            "browser_click" => Action::Click(parse(args)?),
            "browser_fill" => Action::Fill(parse(args)?),
            "browser_press" => Action::Press(parse(args)?),
            "browser_select_option" => Action::Select(parse(args)?),
            "browser_back" => Action::Back(parse(args)?),
            _ => return Err(ExternalError::Unsupported.into()),
        };
        let id = match &action {
            Action::Click(a) => &a.page_id,
            Action::Fill(a) => &a.page_id,
            Action::Press(a) => &a.page_id,
            Action::Select(a) => &a.page_id,
            Action::Back(a) => &a.page_id,
        };
        let page = self.select(external, id).await?;
        let before = self.identities();
        let (method, params) = match action {
            Action::Click(a) => (
                "browser_click",
                json!({"target":self.reference(&page.id,&a.reference)?}),
            ),
            Action::Fill(a) => (
                "browser_type",
                json!({"target":self.reference(&page.id,&a.reference)?,
                "text":a.value,"submit":a.press_enter}),
            ),
            Action::Press(a) => {
                let reference = self.reference(&page.id, &a.reference)?;
                // The upstream keyboard tool targets the focused element.
                // Focus the exact reviewed element and verify focus first.
                let focus=rpc(external,"browser_evaluate",json!({"target":reference,
                    "function":"element => { element.focus(); return document.activeElement === element; }"})).await?;
                let result = object(&focus)?;
                if result
                    .split_once("### Result\n")
                    .and_then(|(_, v)| v.lines().next())
                    .is_none_or(|v| v.trim() != "true")
                {
                    return Err(ExternalError::StaleTarget.into());
                }
                ("browser_press_key", json!({"key":a.key}))
            }
            Action::Select(a) => (
                "browser_select_option",
                json!({"target":self.reference(&page.id,&a.reference)?,
                "values":[a.value]}),
            ),
            Action::Back(_) => ("browser_navigate_back", json!({})),
        };
        self.invalidate(&page.id);
        rpc(external, method, params).await?;
        Ok(CallToolResult::structured(
            self.after(external, &before, page.tab.index, &page.id)
                .await?,
        ))
    }
    pub(crate) async fn dispatch(
        &mut self,
        external: &External,
        name: &str,
        args: Value,
        settings: &Settings,
    ) -> std::result::Result<CallToolResult, ExternalError> {
        match self.dispatch_inner(external, name, args, settings).await {
            Ok(reply) => Ok(reply),
            Err(AdapterFailure::Contract(error)) => Err(error),
            Err(AdapterFailure::Upstream(reply)) => Ok(reply),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_actual_ax_metadata_can_become_a_reference() {
        let line =
            r#"  - button "Label [ref=e999] \"quoted\"" [disabled] [ref=e3]: payload [ref=e42]"#;
        let node = ax_ref(line).unwrap();
        assert_eq!(node.raw, "e3");
        assert_eq!(node.name, "Label [ref=e999] \"quoted\"");
        assert_eq!(&line[node.start..node.end], "[ref=e3]");
        assert!(node.disabled);
        assert!(ax_ref(r#"- text: [ref=e1]"#).is_none());
        assert!(ax_ref(r#"- button "[ref=e1]""#).is_none());
        assert!(ax_ref(r#"- button "X" [ref=e1] [ref=e2]"#).is_none());
        assert!(ax_ref(r#"- button "X" [ref=e../]"#).is_none());
        assert_eq!(ax_ref("- generic [ref=e1]:").unwrap().raw, "e1");
    }

    #[test]
    fn snapshot_bounds_and_ref_scope_do_not_admit_hidden_or_duplicate_handles() {
        let mut a = Adapter::default();
        a.reconcile(vec![Tab {
            index: 0,
            title: "Fixture".into(),
            url: "https://fixture.example/".into(),
            current: true,
        }]);
        let p = a.pages[0].clone();
        let reply = CallToolResult::success(vec![rmcp::model::ContentBlock::text(
            "### Snapshot\n```yaml\n- button \"First\" [ref=e1]\n- button \"Second\" [ref=e2]\n```",
        )]);
        let v = a
            .normalize_snapshot(&p, &reply, 4096, 1)
            .unwrap_or_else(|_| panic!("snapshot rejected"));
        assert_eq!(v["element_count"], 1);
        assert_eq!(a.refs.len(), 1);
        let id = v["elements"][0]["ref"].as_str().unwrap().to_owned();
        assert!(a.reference(&p.id, &id).is_ok());
        let v = a
            .normalize_snapshot(&p, &reply, 5, 20)
            .unwrap_or_else(|_| panic!("bounded snapshot rejected"));
        assert_eq!(v["text_truncated"], true);
        assert!(a.refs.is_empty());
        assert!(a.reference(&p.id, &id).is_err());
        let duplicate = CallToolResult::success(vec![rmcp::model::ContentBlock::text(
            "### Snapshot\n```yaml\n- button \"First\" [ref=e1]\n- button \"Second\" [ref=e1]\n```",
        )]);
        assert!(a.normalize_snapshot(&p, &duplicate, 4096, 20).is_err());
        assert!(a.refs.is_empty());
    }

    #[test]
    fn unrelated_tab_changes_preserve_other_external_handles() {
        let tab = |index, title: &str, url: &str, current| Tab {
            index,
            title: title.into(),
            url: url.into(),
            current,
        };
        let mut adapter = Adapter::default();
        adapter.reconcile(vec![
            tab(0, "One", "https://one.example/", true),
            tab(1, "Two", "https://two.example/", false),
        ]);
        let one = adapter.pages[0].id.clone();
        let two = adapter.pages[1].id.clone();

        // An inserted or reordered neighboring tab must not make an agent
        // lose a still-identifiable Chrome tab.
        adapter.reconcile(vec![
            tab(0, "Three", "https://three.example/", false),
            tab(1, "Two", "https://two.example/", true),
            tab(2, "One", "https://one.example/", false),
        ]);
        assert_eq!(adapter.pages[1].id, two);
        assert_eq!(adapter.pages[2].id, one);
        assert_eq!(adapter.pages[1].tab.index, 1);
        assert_eq!(adapter.pages[2].tab.index, 2);

        // Navigation invalidates just the changed page, not other tabs.
        adapter.reconcile(vec![
            tab(0, "Three", "https://three.example/", false),
            tab(1, "Two", "https://changed.example/", true),
            tab(2, "One", "https://one.example/", false),
        ]);
        assert_ne!(adapter.pages[1].id, two);
        assert_eq!(adapter.pages[2].id, one);
        assert!(adapter.lookup(&one).is_ok());
        assert!(adapter.lookup(&two).is_err());

        // Indistinguishable tabs must never retain a guessed handle.
        adapter.reconcile(vec![
            tab(0, "One", "https://one.example/", true),
            tab(1, "One", "https://one.example/", false),
        ]);
        assert!(!adapter.addressable(&adapter.pages[0].tab));
        assert!(!adapter.addressable(&adapter.pages[1].tab));
        assert!(adapter.lookup(&one).is_err());
    }
}
