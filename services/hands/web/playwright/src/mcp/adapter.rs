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

fn supported_common(names: &BTreeMap<&str, &Tool>) -> Vec<&'static str> {
    COMMON
        .iter()
        .filter(|(_, needs)| needs.iter().all(|name| names.contains_key(name)))
        .map(|(name, _)| *name)
        .collect()
}

fn supported_advanced(names: &BTreeMap<&str, &Tool>) -> Vec<Value> {
    if !names.contains_key("browser_tabs") {
        return Vec::new();
    }
    ADVANCED
        .iter()
        .filter_map(|(operation, name)| {
            names.get(name).map(|tool| {
                json!({
                    "operation":operation,"input_schema":tool.input_schema,
                    "unsafe":*operation=="run_code_unsafe"
                })
            })
        })
        .collect()
}

pub(crate) fn capabilities(tools: &[Tool]) -> Value {
    let names: BTreeMap<_, _> = tools
        .iter()
        .filter_map(|tool| tool.name.strip_prefix("external_").map(|name| (name, tool)))
        .collect();
    json!({"common":supported_common(&names),"advanced":supported_advanced(&names),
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
#[derive(Debug)]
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
fn valid_ax_reference(raw: &str) -> bool {
    (2..=64).contains(&raw.len())
        && raw.starts_with('e')
        && raw[1..].bytes().all(|byte| byte.is_ascii_digit())
}

struct AxCursor<'a> {
    node: &'a str,
    offset: usize,
    at: usize,
    name: String,
    found: Option<(usize, usize, &'a str)>,
    disabled: bool,
}

fn quoted_byte_ends_name(byte: u8, escaped: &mut bool) -> bool {
    if *escaped {
        *escaped = false;
        return false;
    }
    if byte == b'\\' {
        *escaped = true;
        return false;
    }
    byte == b'"'
}

type AxTransformation<'a> = (String, Option<(String, AxRef<'a>)>);

impl<'a> AxCursor<'a> {
    fn new(node: &'a str, offset: usize, at: usize) -> Self {
        Self {
            node,
            offset,
            at,
            name: String::new(),
            found: None,
            disabled: false,
        }
    }

    fn quoted_name(&mut self) -> Option<()> {
        let bytes = self.node.as_bytes();
        let begin = self.at;
        self.at += 1;
        let mut escaped = false;
        loop {
            let byte = *bytes.get(self.at)?;
            self.at += 1;
            if quoted_byte_ends_name(byte, &mut escaped) {
                break;
            }
        }
        self.name = serde_json::from_str(&self.node[begin..self.at]).ok()?;
        Some(())
    }

    fn marker(&mut self) -> Option<()> {
        let begin = self.at;
        let end = self.node[self.at..].find(']')? + self.at + 1;
        let marker = &self.node[begin + 1..end - 1];
        if let Some(raw) = marker.strip_prefix("ref=") {
            if self.found.is_some() || !valid_ax_reference(raw) {
                return None;
            }
            self.found = Some((self.offset + begin, self.offset + end, raw));
        } else if marker == "disabled" {
            self.disabled = true;
        }
        self.at = end;
        Some(())
    }

    fn advance(&mut self) -> Option<bool> {
        let bytes = self.node.as_bytes();
        while self.at < bytes.len() && bytes[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
        if self.at == bytes.len() || bytes[self.at] == b':' {
            return Some(false);
        }
        match bytes[self.at] {
            b'"' => self.quoted_name()?,
            b'[' => self.marker()?,
            _ => return None,
        }
        Some(true)
    }

    fn finish(self, role: &'a str) -> Option<AxRef<'a>> {
        let (start, end, raw) = self.found?;
        Some(AxRef {
            start,
            end,
            raw,
            role,
            name: self.name,
            disabled: self.disabled,
        })
    }
}

fn ax_ref(line: &str) -> Option<AxRef<'_>> {
    let node = line.trim_start().strip_prefix("- ")?;
    let offset = line.len() - node.len();
    let role_end = node
        .find(|c: char| c.is_whitespace() || c == ':')
        .unwrap_or(node.len());
    let role = &node[..role_end];
    if role.is_empty() || !role.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let mut cursor = AxCursor::new(node, offset, role_end);
    while cursor.advance()? {}
    cursor.finish(role)
}

fn tab_title_and_url(raw: &str) -> Result<(&str, &str)> {
    raw.strip_prefix('[')
        .and_then(|value| value.rsplit_once("]("))
        .and_then(|(title, url)| url.strip_suffix(')').map(|url| (title, url)))
        .ok_or(ExternalError::InvalidReply.into())
}

fn parse_tab_line(line: &str, expected_index: usize) -> Result<Tab> {
    let (index, rest) = line
        .strip_prefix("- ")
        .and_then(|value| value.split_once(": "))
        .ok_or(ExternalError::InvalidReply)?;
    let index = parsed_tab_index(index, expected_index)?;
    let (current, rest) = rest
        .strip_prefix("(current) ")
        .map_or((false, rest), |value| (true, value));
    let (title, url) = tab_title_and_url(rest)?;
    if url::Url::parse(url).is_err() {
        return Err(ExternalError::InvalidReply.into());
    }
    Ok(Tab {
        index,
        title: title.into(),
        url: url.into(),
        current,
    })
}

fn tab_result_section(text: &str) -> Result<&str> {
    let section = text
        .split_once("### Result\n")
        .map(|(_, rest)| rest)
        .ok_or(ExternalError::InvalidReply)?;
    Ok(section.split("\n### ").next().unwrap_or(section).trim())
}

fn parsed_tab_index(raw: &str, expected: usize) -> Result<usize> {
    let index = raw
        .parse::<usize>()
        .map_err(|_| ExternalError::InvalidReply)?;
    if index != expected || index >= MAX_TABS {
        return Err(ExternalError::InvalidReply.into());
    }
    Ok(index)
}

fn parse_tabs(reply: &CallToolResult) -> Result<Vec<Tab>> {
    let text = object(reply)?;
    let section = tab_result_section(&text)?;
    if matches!(section, "No open tabs." | "No open tabs" | "(no open tabs)") {
        return Ok(vec![]);
    }
    let mut tabs = Vec::new();
    for line in section
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        tabs.push(parse_tab_line(line, tabs.len())?);
    }
    if tabs.is_empty() || tabs.iter().filter(|tab| tab.current).count() != 1 {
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

enum InteractionAction {
    Click(Ref),
    Fill(Fill),
    Press(Press),
    Select(Select),
    Back(Page),
}

impl InteractionAction {
    fn parse(name: &str, value: Value) -> Result<Self> {
        Ok(match name {
            "browser_click" => Self::Click(parse(value)?),
            "browser_fill" => Self::Fill(parse(value)?),
            "browser_press" => Self::Press(parse(value)?),
            "browser_select_option" => Self::Select(parse(value)?),
            "browser_back" => Self::Back(parse(value)?),
            _ => return Err(ExternalError::Unsupported.into()),
        })
    }

    fn page_id(&self) -> &str {
        match self {
            Self::Click(a) => &a.page_id,
            Self::Fill(a) => &a.page_id,
            Self::Press(a) => &a.page_id,
            Self::Select(a) => &a.page_id,
            Self::Back(a) => &a.page_id,
        }
    }

    fn standard_upstream(
        self,
        adapter: &Adapter,
        page: &PageHandle,
    ) -> Result<(&'static str, Value)> {
        Ok(match self {
            Self::Click(a) => (
                "browser_click",
                json!({"target":adapter.reference(&page.id,&a.reference)?}),
            ),
            Self::Fill(a) => (
                "browser_type",
                json!({"target":adapter.reference(&page.id,&a.reference)?,
                    "text":a.value,"submit":a.press_enter}),
            ),
            Self::Select(a) => (
                "browser_select_option",
                json!({"target":adapter.reference(&page.id,&a.reference)?,
                    "values":[a.value]}),
            ),
            Self::Back(_) => ("browser_navigate_back", json!({})),
            Self::Press(_) => return Err(ExternalError::Unsupported.into()),
        })
    }

    async fn upstream(
        self,
        adapter: &Adapter,
        external: &External,
        page: &PageHandle,
    ) -> Result<(&'static str, Value)> {
        match self {
            Self::Press(a) => {
                adapter
                    .focus_for_key(external, &page.id, &a.reference)
                    .await?;
                Ok(("browser_press_key", json!({"key":a.key})))
            }
            other => other.standard_upstream(adapter, page),
        }
    }
}

struct SnapshotLimits {
    text: usize,
    elements: usize,
}

impl SnapshotLimits {
    fn new(args: &Snapshot, settings: &Settings) -> Result<Self> {
        let text = args
            .max_text_chars
            .unwrap_or(settings.max_snapshot_text_chars)
            .min(settings.max_snapshot_text_chars);
        let elements = args
            .max_elements
            .unwrap_or(settings.max_snapshot_elements)
            .min(settings.max_snapshot_elements);
        if text == 0 || elements == 0 {
            return Err(ExternalError::Invalid.into());
        }
        Ok(Self { text, elements })
    }
}

fn snapshot_yaml(text: &str) -> Result<&str> {
    text.split_once("### Snapshot\n")
        .map(|(_, value)| value)
        .and_then(|value| value.strip_prefix("```yaml\n"))
        .and_then(|value| value.split_once("\n```").map(|(value, _)| value))
        .ok_or(ExternalError::InvalidReply.into())
}

struct SnapshotAccumulator<'a> {
    refs: &'a mut BTreeMap<String, Reference>,
    page_id: &'a str,
    remaining: usize,
    element_limit: usize,
    elements: Vec<Value>,
    text: String,
    truncated: bool,
    seen: BTreeSet<String>,
}

impl<'a> SnapshotAccumulator<'a> {
    fn new(
        refs: &'a mut BTreeMap<String, Reference>,
        page_id: &'a str,
        text_limit: usize,
        element_limit: usize,
    ) -> Self {
        refs.clear();
        Self {
            refs,
            page_id,
            remaining: text_limit,
            element_limit,
            elements: Vec::new(),
            text: String::new(),
            truncated: false,
            seen: BTreeSet::new(),
        }
    }

    fn transform<'b>(&mut self, line: &'b str) -> Result<AxTransformation<'b>> {
        let Some(node) = ax_ref(line) else {
            return Ok((line.to_owned(), None));
        };
        if !self.seen.insert(node.raw.to_owned()) {
            self.refs.clear();
            return Err(ExternalError::InvalidReply.into());
        }
        if self.elements.len() >= self.element_limit {
            return Ok((
                format!("{}{}", &line[..node.start], &line[node.end..]),
                None,
            ));
        }
        let id = format!("{REF_PREFIX}{}", Uuid::new_v4().simple());
        let output = format!("{}[ref={id}]{}", &line[..node.start], &line[node.end..]);
        Ok((output, Some((id, node))))
    }

    fn insert_ref(&mut self, id: String, node: AxRef<'_>) {
        self.refs.insert(
            id.clone(),
            Reference {
                page: self.page_id.to_owned(),
                upstream: node.raw.into(),
            },
        );
        self.elements.push(json!({
            "ref":id,"role":node.role,"name":node.name,"disabled":node.disabled
        }));
    }

    fn push(&mut self, line: &str) -> Result<bool> {
        let (output, element) = self.transform(line)?;
        let size = output.chars().count() + 1;
        if size > self.remaining {
            // Do not publish a ref whose text the caller cannot see.
            self.text.extend(output.chars().take(self.remaining));
            self.truncated = true;
            return Ok(false);
        }
        if let Some((id, node)) = element {
            self.insert_ref(id, node);
        }
        self.remaining -= size;
        self.text.push_str(&output);
        self.text.push('\n');
        Ok(true)
    }

    fn finish(self, page: &PageHandle) -> Value {
        let mut result = page.summary(true);
        result["text"] = json!(self.text);
        result["text_truncated"] = json!(self.truncated);
        result["element_count"] = json!(self.elements.len());
        result["elements"] = json!(self.elements);
        result["snapshot_format"] = json!("accessibility");
        result
    }
}

fn screenshot_png(reply: &CallToolResult) -> Result<Vec<u8>> {
    let image = reply
        .content
        .iter()
        .find_map(|block| block.as_image())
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
    Ok(bytes)
}

async fn publish_screenshot(store: Workspace, args: Screenshot, bytes: Vec<u8>) -> Result<Value> {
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

impl Adapter {
    pub(crate) fn invalidate_references(&mut self) {
        self.refs.clear();
    }

    fn same_inventory(&self, tabs: &[Tab]) -> bool {
        tabs.len() == self.pages.len()
            && tabs
                .iter()
                .zip(&self.pages)
                .all(|(tab, page)| tab.same(&page.tab))
    }

    fn reconciled_handle(tab: &Tab, previous: &[PageHandle], next: &[Tab]) -> PageHandle {
        let old_matches = previous
            .iter()
            .filter(|page| page.tab.identity(tab))
            .count();
        let new_matches = next.iter().filter(|other| other.identity(tab)).count();
        let preserved = (old_matches == 1 && new_matches == 1)
            .then(|| {
                previous
                    .iter()
                    .find(|page| page.tab.identity(tab))
                    .map(|page| page.id.clone())
            })
            .flatten();
        PageHandle {
            id: preserved.unwrap_or_else(|| format!("{PAGE_PREFIX}{}", Uuid::new_v4().simple())),
            tab: tab.clone(),
        }
    }

    fn reconcile(&mut self, tabs: Vec<Tab>) {
        if self.same_inventory(&tabs) {
            for (page, tab) in self.pages.iter_mut().zip(tabs) {
                page.tab.current = tab.current;
            }
            return;
        }
        // Positional indices are not stable identities. Preserve a handle
        // only when its title and URL are unique in both inventories.
        self.refs.clear();
        let previous = std::mem::take(&mut self.pages);
        self.pages = tabs
            .iter()
            .map(|tab| Self::reconciled_handle(tab, &previous, &tabs))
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
    fn verified_action_result(&self, before: &[Tab], index: usize, id: &str) -> bool {
        self.same_other_tabs(before, index)
            && self
                .pages
                .get(index)
                .is_some_and(|page| page.tab.current && self.addressable(&page.tab))
            && !self
                .pages
                .iter()
                .any(|other| other.id == id && other.tab.index != index)
    }

    async fn after(
        &mut self,
        external: &External,
        before: &[Tab],
        index: usize,
        original_id: &str,
    ) -> Result<Value> {
        // An out-of-band navigation may rotate handles. Verify all other
        // tabs and the selected current target before preserving this ID.
        self.refresh(external)
            .await
            .map_err(|_| ExternalError::OutcomeUnverified)?;
        if !self.verified_action_result(before, index, original_id) {
            return Err(ExternalError::OutcomeUnverified.into());
        }
        let page = self
            .pages
            .get_mut(index)
            .ok_or(ExternalError::OutcomeUnverified)?;
        page.id = original_id.to_owned();
        Ok(page.summary(true))
    }
    async fn open_selected(
        &mut self,
        external: &External,
        page_id: &str,
        url: &str,
    ) -> Result<Value> {
        let page = self.select(external, page_id).await?;
        let before = self.identities();
        self.invalidate(&page.id);
        rpc(external, "browser_navigate", json!({"url":url})).await?;
        self.after(external, &before, page.tab.index, &page.id)
            .await
    }

    fn unchanged_after_new_tab(&self, before: &[Tab], current: &PageHandle) -> bool {
        let remaining = self
            .pages
            .iter()
            .filter(|page| page.id != current.id)
            .map(|page| &page.tab);
        remaining.zip(before).all(|(page, old)| page.identity(old))
            && self.addressable(&current.tab)
    }

    fn verify_new_page(&self, before: &[Tab]) -> Result<Value> {
        if self.pages.len() != before.len() + 1 {
            return Err(ExternalError::OutcomeUnverified.into());
        }
        let current = self
            .pages
            .iter()
            .find(|page| page.tab.current)
            .ok_or(ExternalError::OutcomeUnverified)?;
        if !self.unchanged_after_new_tab(before, current) {
            return Err(ExternalError::OutcomeUnverified.into());
        }
        Ok(current.summary(true))
    }

    async fn open_new(
        &mut self,
        external: &External,
        url: &str,
        requested_new_tab: bool,
    ) -> Result<Value> {
        self.refresh(external).await?;
        if !self.pages.is_empty() && !requested_new_tab {
            return Err(ExternalError::NewTabConfirmationRequired.into());
        }
        let before = self.identities();
        let reply = rpc(external, "browser_tabs", json!({"action":"new","url":url})).await?;
        let tabs = parse_tabs(&reply).map_err(|_| ExternalError::OutcomeUnverified)?;
        self.reconcile(tabs);
        self.refresh(external)
            .await
            .map_err(|_| ExternalError::OutcomeUnverified)?;
        self.verify_new_page(&before)
    }

    async fn open(&mut self, external: &External, args: Open) -> Result<Value> {
        // Native navigation validator owns scheme and destination safety.
        let url =
            super::super::browser::navigation_url(&args.url).map_err(|_| ExternalError::Invalid)?;
        if !args.page_id.is_empty() {
            if args.new_tab {
                return Err(ExternalError::Invalid.into());
            }
            return self.open_selected(external, &args.page_id, &url).await;
        }
        // Never create a second tab without explicit new_tab confirmation.
        self.open_new(external, &url, args.new_tab).await
    }
    fn normalize_snapshot(
        &mut self,
        page: &PageHandle,
        reply: &CallToolResult,
        text_limit: usize,
        element_limit: usize,
    ) -> Result<Value> {
        let text = object(reply)?;
        let snapshot = snapshot_yaml(&text)?;
        let mut output =
            SnapshotAccumulator::new(&mut self.refs, &page.id, text_limit, element_limit);
        for line in snapshot.lines() {
            if !output.push(line)? {
                break;
            }
        }
        Ok(output.finish(page))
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
        let bytes = screenshot_png(&reply)?;
        publish_screenshot(store, args, bytes).await
    }
    fn resolve_target(&self, page: &str, raw: &str) -> Result<String> {
        if let Some(selector) = raw.strip_prefix("selector:") {
            if selector.trim().is_empty() {
                return Err(ExternalError::Invalid.into());
            }
            return Ok(selector.to_owned());
        }
        self.reference(page, raw)
    }

    fn remap_object(&self, page: &str, map: &mut serde_json::Map<String, Value>) -> Result<()> {
        for (key, value) in map {
            if matches!(key.as_str(), "target" | "startTarget" | "endTarget") {
                let raw = value.as_str().ok_or(ExternalError::Invalid)?;
                *value = json!(self.resolve_target(page, raw)?);
            } else {
                self.remap_targets(page, value)?;
            }
        }
        Ok(())
    }

    // Translate references in explicitly selected provider-specific methods.
    // A selector must be explicitly prefixed; never mistake an old AX/native
    // ref for an upstream selector.
    fn remap_targets(&self, page: &str, args: &mut Value) -> Result<()> {
        match args {
            Value::Object(map) => self.remap_object(page, map)?,
            Value::Array(values) => {
                for value in values {
                    self.remap_targets(page, value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    async fn focus_for_key(
        &self,
        external: &External,
        page_id: &str,
        reference: &str,
    ) -> Result<()> {
        let target = self.reference(page_id, reference)?;
        // Upstream keyboard input targets the focused element; verify focus.
        let focus = rpc(external, "browser_evaluate", json!({
            "target":target,
            "function":"element => { element.focus(); return document.activeElement === element; }"
        })).await?;
        let result = object(&focus)?;
        let verified = result
            .split_once("### Result\n")
            .and_then(|(_, text)| text.lines().next())
            .is_some_and(|value| value.trim() == "true");
        if !verified {
            return Err(ExternalError::StaleTarget.into());
        }
        Ok(())
    }

    async fn dispatch_pages(&mut self, external: &External, args: Value) -> Result<CallToolResult> {
        let _: Empty = parse(args)?;
        self.refresh(external).await?;
        Ok(CallToolResult::structured(self.list()))
    }

    async fn dispatch_capability(
        &mut self,
        external: &External,
        args: Value,
    ) -> Result<CallToolResult> {
        let mut args: Advanced = parse(args)?;
        let method = ADVANCED
            .iter()
            .find_map(|(op, name)| (*op == args.operation).then_some(*name))
            .ok_or(ExternalError::Unsupported)?;
        if !args.arguments.is_object() {
            return Err(ExternalError::Invalid.into());
        }
        let page = self.select(external, &args.page_id).await?;
        self.remap_targets(&page.id, &mut args.arguments)?;
        self.invalidate(&page.id);
        // Provider-specific output remains raw; next ordinary operation
        // verifies tab identity rather than replaying this mutation.
        rpc(external, method, args.arguments).await
    }

    async fn dispatch_snapshot(
        &mut self,
        external: &External,
        args: Value,
        settings: &Settings,
    ) -> Result<CallToolResult> {
        let args: Snapshot = parse(args)?;
        let limits = SnapshotLimits::new(&args, settings)?;
        let page = self.select(external, &args.page_id).await?;
        let reply = rpc(external, "browser_snapshot", json!({})).await?;
        self.refresh(external).await?;
        let page = self.lookup(&page.id)?;
        if !page.tab.current {
            return Err(ExternalError::StaleTarget.into());
        }
        Ok(CallToolResult::structured(self.normalize_snapshot(
            &page,
            &reply,
            limits.text,
            limits.elements,
        )?))
    }

    fn confirms_close(&self, before: &[Tab], closed_index: usize) -> bool {
        let remaining = before
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != closed_index)
            .map(|(_, tab)| tab);
        self.pages.len() + 1 == before.len()
            && self
                .pages
                .iter()
                .zip(remaining)
                .all(|(page, tab)| page.tab.identity(tab))
    }

    async fn close_selected_tab(&mut self, external: &External, page: &PageHandle) -> Result<()> {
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
        Ok(())
    }

    async fn dispatch_close(&mut self, external: &External, args: Value) -> Result<CallToolResult> {
        let args: Page = parse(args)?;
        let page = self.select(external, &args.page_id).await?;
        let before = self.identities();
        self.close_selected_tab(external, &page).await?;
        if !self.confirms_close(&before, page.tab.index) {
            return Err(ExternalError::OutcomeUnverified.into());
        }
        Ok(CallToolResult::structured(
            json!({"page_id":page.id,"closed":true}),
        ))
    }

    async fn dispatch_action(
        &mut self,
        external: &External,
        name: &str,
        args: Value,
    ) -> Result<CallToolResult> {
        let action = InteractionAction::parse(name, args)?;
        let page = self.select(external, action.page_id()).await?;
        let before = self.identities();
        let (method, arguments) = action.upstream(self, external, &page).await?;
        self.invalidate(&page.id);
        rpc(external, method, arguments).await?;
        let result = self
            .after(external, &before, page.tab.index, &page.id)
            .await?;
        Ok(CallToolResult::structured(result))
    }

    async fn dispatch_inner(
        &mut self,
        external: &External,
        name: &str,
        args: Value,
        settings: &Settings,
    ) -> Result<CallToolResult> {
        match name {
            "browser_pages" => self.dispatch_pages(external, args).await,
            "browser_open" => Ok(CallToolResult::structured(
                self.open(external, parse(args)?).await?,
            )),
            "browser_screenshot" => Ok(CallToolResult::structured(
                self.screenshot(external, parse(args)?, settings).await?,
            )),
            "browser_capability" => self.dispatch_capability(external, args).await,
            "browser_snapshot" => self.dispatch_snapshot(external, args, settings).await,
            "browser_close_page" => self.dispatch_close(external, args).await,
            _ => self.dispatch_action(external, name, args).await,
        }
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
    fn tab(index: usize, title: &str, url: &str, current: bool) -> Tab {
        Tab {
            index,
            title: title.into(),
            url: url.into(),
            current,
        }
    }

    fn two_tabs() -> (Adapter, String, String) {
        let mut adapter = Adapter::default();
        adapter.reconcile(vec![
            tab(0, "One", "https://one.example/", true),
            tab(1, "Two", "https://two.example/", false),
        ]);
        let one = adapter.pages[0].id.clone();
        let two = adapter.pages[1].id.clone();
        (adapter, one, two)
    }

    fn changed_tabs(navigated: bool) -> Vec<Tab> {
        vec![
            tab(0, "Three", "https://three.example/", false),
            tab(
                1,
                "Two",
                if navigated {
                    "https://changed.example/"
                } else {
                    "https://two.example/"
                },
                true,
            ),
            tab(2, "One", "https://one.example/", false),
        ]
    }

    fn snapshot_fixture() -> (Adapter, PageHandle, CallToolResult) {
        let mut adapter = Adapter::default();
        adapter.reconcile(vec![tab(0, "Fixture", "https://fixture.example/", true)]);
        let page = adapter.pages[0].clone();
        let reply = CallToolResult::success(vec![rmcp::model::ContentBlock::text(
            "### Snapshot\n```yaml\n- button \"First\" [ref=e1]\n- button \"Second\" [ref=e2]\n```",
        )]);
        (adapter, page, reply)
    }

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
        let (mut adapter, page, reply) = snapshot_fixture();
        let result = adapter
            .normalize_snapshot(&page, &reply, 4096, 1)
            .unwrap_or_else(|_| panic!("fixture snapshot invalid"));
        assert_eq!(result["element_count"], 1);
        assert_eq!(adapter.refs.len(), 1);
        let id = result["elements"][0]["ref"].as_str().unwrap().to_owned();
        assert!(adapter.reference(&page.id, &id).is_ok());
        let truncated = adapter
            .normalize_snapshot(&page, &reply, 5, 20)
            .unwrap_or_else(|_| panic!("fixture snapshot invalid"));
        assert_eq!(truncated["text_truncated"], true);
        assert!(adapter.refs.is_empty());
        assert!(adapter.reference(&page.id, &id).is_err());
    }

    #[test]
    fn duplicate_upstream_refs_never_become_addressable() {
        let (mut adapter, page, _) = snapshot_fixture();
        let reply = CallToolResult::success(vec![rmcp::model::ContentBlock::text(
            "### Snapshot\n```yaml\n- button \"First\" [ref=e1]\n- button \"Second\" [ref=e1]\n```",
        )]);
        assert!(adapter.normalize_snapshot(&page, &reply, 4096, 20).is_err());
        assert!(adapter.refs.is_empty());
    }

    #[test]
    fn unrelated_tab_changes_preserve_other_external_handles() {
        let (mut adapter, one, two) = two_tabs();
        adapter.reconcile(changed_tabs(false));
        assert_eq!(adapter.pages[1].id, two);
        assert_eq!(adapter.pages[2].id, one);
        assert_eq!(adapter.pages[1].tab.index, 1);
        assert_eq!(adapter.pages[2].tab.index, 2);
    }

    #[test]
    fn changed_external_tab_rotates_only_its_handle() {
        let (mut adapter, one, two) = two_tabs();
        adapter.reconcile(changed_tabs(false));
        adapter.reconcile(changed_tabs(true));
        assert_ne!(adapter.pages[1].id, two);
        assert_eq!(adapter.pages[2].id, one);
        assert!(adapter.lookup(&one).is_ok());
        assert!(adapter.lookup(&two).is_err());
    }

    #[test]
    fn ambiguous_duplicate_tabs_never_keep_guessed_handles() {
        let (mut adapter, one, _) = two_tabs();
        adapter.reconcile(vec![
            tab(0, "One", "https://one.example/", true),
            tab(1, "One", "https://one.example/", false),
        ]);
        assert!(!adapter.addressable(&adapter.pages[0].tab));
        assert!(!adapter.addressable(&adapter.pages[1].tab));
        assert!(adapter.lookup(&one).is_err());
    }
}
