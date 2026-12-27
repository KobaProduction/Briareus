//! Browser target identity, per-page authorization and activity ownership.
//! This registry is in-memory; only policy is persisted by PolicyStore.
use crate::policy::{Policy, TabPolicy};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use thiserror::Error;

const CLOSED_LIMIT: usize = 20;

// Reserved, non-navigable through the public browser API. Chromium on
// Linux exits when its last window closes. This inert page exists only
// to keep the persistent browser alive while there are no managed tabs.
pub(crate) const IDLE_TARGET_URL: &str = "about:blank#briareus-v1-idle";

#[derive(Debug, Error)]
pub enum TabError {
    #[error("browser page not found; call browser_pages to inspect current tabs")]
    Missing,
    #[error("browser page is closing")]
    Closing,
    #[error("browser tab limit reached ({0}); close a tab first")]
    Limit(usize),
    #[error("browser page label must be at most 120 characters")]
    Label,
    #[error("browser operator session is not active")]
    Operator,
    #[error("invalid browser target inventory")]
    Inventory,
    #[error("browser registry unavailable")]
    Registry,
}
type Result<T> = std::result::Result<T, TabError>;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TargetInfo {
    pub target_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub browser_context_id: Option<String>,
}
impl TargetInfo {
    pub(crate) fn default_page(&self, other_contexts: &BTreeSet<String>) -> bool {
        self.kind == "page"
            && !self
                .browser_context_id
                .as_ref()
                .is_some_and(|id| other_contexts.contains(id))
    }

    pub(crate) fn idle(&self) -> bool {
        self.url == IDLE_TARGET_URL
    }

    fn valid(&self) -> bool {
        !self.target_id.is_empty()
            && self.target_id.len() <= 128
            && self
                .target_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTab {
    pub url: String,
    pub label: String,
    pub agent_access: bool,
}
struct Tab {
    target: TargetInfo,
    label: String,
    last_used: Instant,
    busy: usize,
    closing: bool,
    viewport: Option<(u32, u32)>,
    viewport_revision: u64,
}
#[derive(Default)]
struct State {
    tabs: BTreeMap<String, Tab>,
    operators: BTreeMap<String, String>,
    all_busy: usize,
    closed: VecDeque<ClosedTab>,
    reserved: usize,
}

pub type ViewportState = (Option<(u32, u32)>, u64);

#[derive(Clone, Default)]
pub struct Tabs(Arc<Mutex<State>>);

impl Tab {
    fn last_activity_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(self.last_used.elapsed())
            .as_millis() as u64
    }
    fn updated(target: TargetInfo, old: Option<Self>) -> Self {
        match old {
            Some(mut tab) => {
                if tab.target.url != target.url {
                    tab.last_used = Instant::now();
                }
                tab.target = target;
                tab
            }
            None => Self {
                target,
                label: String::new(),
                last_used: Instant::now(),
                busy: 0,
                closing: false,
                viewport: None,
                viewport_revision: 0,
            },
        }
    }

    fn eligible_for_idle_close(&self, policy: &TabPolicy, now: Instant) -> bool {
        self.busy == 0
            && !self.closing
            && now.saturating_duration_since(self.last_used)
                >= Duration::from_secs(policy.idle_timeout_seconds)
    }
}

fn filtered_targets(
    targets: Vec<TargetInfo>,
    other_contexts: &BTreeSet<String>,
) -> Result<BTreeMap<String, TargetInfo>> {
    let mut next = BTreeMap::new();
    for target in targets {
        if !target.default_page(other_contexts) || target.idle() {
            continue;
        }
        if !target.valid() || next.insert(target.target_id.clone(), target).is_some() {
            return Err(TabError::Inventory);
        }
    }
    Ok(next)
}

impl State {
    fn reconcile(&mut self, next: BTreeMap<String, TargetInfo>) {
        let mut previous = std::mem::take(&mut self.tabs);
        self.tabs = next
            .into_iter()
            .map(|(id, target)| {
                let tab = Tab::updated(target, previous.remove(&id));
                (id, tab)
            })
            .collect();
        let live: BTreeSet<_> = self.tabs.keys().cloned().collect();
        for selected in self.operators.values_mut() {
            if !live.contains(selected) {
                selected.clear();
            }
        }
    }
}

impl Tabs {
    /// Replace observed default-context inventory. Never publish incognito targets.
    pub fn refresh(
        &self,
        targets: Vec<TargetInfo>,
        other_contexts: &BTreeSet<String>,
    ) -> Result<()> {
        let next = filtered_targets(targets, other_contexts)?;
        self.0
            .lock()
            .map_err(|_| TabError::Registry)?
            .reconcile(next);
        Ok(())
    }

    fn item(tab: &Tab, policy: &Policy, operator: bool) -> Value {
        let access = policy.agent_access(&tab.target.target_id);
        let mut result = json!({
            "page_id":tab.target.target_id,
            "label":tab.label,
            "page_agent_access":policy.page_access(&tab.target.target_id),
            "agent_access":access,
            "url":if operator||access{tab.target.url.as_str()}else{""},
            "title":if operator||access{tab.target.title.as_str()}else{""},
        });
        if operator {
            result["last_activity_ms"] = json!(tab.last_activity_ms());
        }
        if !operator && !access {
            result["locked"] = json!(true);
        }
        result
    }
    /// Confirmed metrics changes invalidate existing page screencasts, not CDP.
    pub fn confirm_viewport(&self, id: &str, width: f64, height: f64) -> Result<u64> {
        if !(1. ..=32768.).contains(&width) || !(1. ..=32768.).contains(&height) {
            return Err(TabError::Inventory);
        }
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        let tab = state.tabs.get_mut(id).ok_or(TabError::Missing)?;
        tab.viewport = Some((width.round() as u32, height.round() as u32));
        tab.viewport_revision = tab.viewport_revision.saturating_add(1);
        Ok(tab.viewport_revision)
    }
    /// Reject frames from a stream started before a confirmed metrics change.
    pub fn observe_frame(&self, id: &str, revision: u64, size: Option<(f64, f64)>) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let Some(tab) = state.tabs.get_mut(id) else {
            return false;
        };
        if tab.closing || tab.viewport_revision != revision {
            return false;
        }
        if let Some((width, height)) = size
            && (1. ..=32768.).contains(&width)
            && (1. ..=32768.).contains(&height)
        {
            tab.viewport = Some((width.round() as u32, height.round() as u32));
        }
        true
    }
    pub fn viewport_state(&self, id: &str) -> ViewportState {
        self.0
            .lock()
            .ok()
            .and_then(|state| {
                state
                    .tabs
                    .get(id)
                    .map(|tab| (tab.viewport, tab.viewport_revision))
            })
            .unwrap_or_default()
    }
    pub fn is_closing_or_missing(&self, id: &str) -> bool {
        self.0
            .lock()
            .map_or(true, |state| state.tabs.get(id).is_none_or(|t| t.closing))
    }
    pub fn contains(&self, id: &str) -> bool {
        self.0.lock().is_ok_and(|state| state.tabs.contains_key(id))
    }
    pub fn summaries(&self, policy: &Policy, operator: bool) -> Result<Vec<Value>> {
        let state = self.0.lock().map_err(|_| TabError::Registry)?;
        Ok(state
            .tabs
            .values()
            .map(|t| Self::item(t, policy, operator))
            .collect())
    }
    pub fn summary(&self, id: &str, policy: &Policy, operator: bool) -> Result<Value> {
        let state = self.0.lock().map_err(|_| TabError::Registry)?;
        let tab = state.tabs.get(id).ok_or(TabError::Missing)?;
        Ok(Self::item(tab, policy, operator))
    }
    pub fn label(&self, id: &str, label: &str) -> Result<()> {
        let label = label.trim();
        if label.chars().count() > 120 {
            return Err(TabError::Label);
        }
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        let tab = state.tabs.get_mut(id).ok_or(TabError::Missing)?;
        tab.label = label.into();
        Ok(())
    }
    pub fn touch(&self, id: &str) {
        if let Ok(mut state) = self.0.lock()
            && let Some(tab) = state.tabs.get_mut(id)
        {
            tab.last_used = Instant::now();
        }
    }
    pub fn acquire(&self, id: &str) -> Result<Activity> {
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        if id.is_empty() {
            state.all_busy += 1;
        } else {
            let tab = state.tabs.get_mut(id).ok_or(TabError::Missing)?;
            if tab.closing {
                return Err(TabError::Closing);
            }
            tab.busy += 1;
            tab.last_used = Instant::now();
        }
        Ok(Activity {
            tabs: self.clone(),
            id: id.into(),
        })
    }
    /// Serialize tab creation against concurrent callers, including the
    /// period between Target.createTarget and inventory confirmation.
    pub fn reserve(&self, policy: &TabPolicy) -> Result<Reservation> {
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        if state.tabs.len() + state.reserved >= policy.max_tabs {
            return Err(TabError::Limit(policy.max_tabs));
        }
        state.reserved += 1;
        Ok(Reservation(self.clone()))
    }
    pub fn reusable(&self, url: &str) -> Result<Option<String>> {
        let group = chrome_group(url);
        if group.is_none() {
            return Ok(None);
        }
        let state = self.0.lock().map_err(|_| TabError::Registry)?;
        Ok(state
            .tabs
            .values()
            .find(|t| !t.closing && chrome_group(&t.target.url) == group)
            .map(|t| t.target.target_id.clone()))
    }
    pub fn operator_count(&self) -> Result<usize> {
        Ok(self
            .0
            .lock()
            .map_err(|_| TabError::Registry)?
            .operators
            .len())
    }
    pub fn operator_reselect(&self, token: &str) -> Result<String> {
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        let current = state
            .operators
            .get(token)
            .ok_or(TabError::Operator)?
            .clone();
        if state.tabs.contains_key(&current) {
            return Ok(current);
        }
        let next = state
            .tabs
            .iter()
            .find(|(_, tab)| !tab.closing)
            .map(|(id, _)| id.clone())
            .unwrap_or_default();
        state.operators.insert(token.into(), next.clone());
        Ok(next)
    }
    pub fn operator_acquire(&self, token: &str) -> Result<()> {
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        if token.is_empty() || state.operators.contains_key(token) {
            return Err(TabError::Operator);
        }
        let selected = state.tabs.keys().next().cloned().unwrap_or_default();
        state.operators.insert(token.into(), selected);
        Ok(())
    }
    pub fn operator_select(&self, token: &str, id: &str) -> Result<()> {
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        if !state.tabs.contains_key(id) {
            return Err(TabError::Missing);
        }
        if state.tabs[id].closing {
            return Err(TabError::Closing);
        }
        let selected = state.operators.get_mut(token).ok_or(TabError::Operator)?;
        *selected = id.into();
        Ok(())
    }
    pub fn selected(&self, token: &str) -> Result<String> {
        self.0
            .lock()
            .map_err(|_| TabError::Registry)?
            .operators
            .get(token)
            .cloned()
            .ok_or(TabError::Operator)
    }
    pub fn operator_release(&self, token: &str) {
        if let Ok(mut state) = self.0.lock() {
            state.operators.remove(token);
        }
    }
    fn closure_lease(&self, id: &str) -> CloseLease {
        CloseLease {
            tabs: self.clone(),
            id: id.into(),
            finished: false,
        }
    }

    /// Reserve closure under the same mutex used by activity acquisition.
    pub fn idle_candidates(&self, policy: &TabPolicy, now: Instant) -> Result<Vec<CloseLease>> {
        if !policy.idle_close_enabled {
            return Ok(Vec::new());
        }
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        if state.all_busy > 0 {
            return Ok(Vec::new());
        }
        let protected: BTreeSet<_> = state.operators.values().cloned().collect();
        let mut result = Vec::new();
        for (id, tab) in &mut state.tabs {
            if tab.eligible_for_idle_close(policy, now) && !protected.contains(id) {
                tab.closing = true;
                result.push(self.closure_lease(id));
            }
        }
        Ok(result)
    }
    pub fn close_lease(&self, id: &str) -> Result<CloseLease> {
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        let tab = state.tabs.get_mut(id).ok_or(TabError::Missing)?;
        if tab.closing {
            return Err(TabError::Closing);
        }
        tab.closing = true;
        Ok(CloseLease {
            tabs: self.clone(),
            id: id.into(),
            finished: false,
        })
    }
    pub fn record_closed(&self, tab: ClosedTab) -> Result<()> {
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        if state.closed.len() == CLOSED_LIMIT {
            state.closed.pop_front();
        }
        state.closed.push_back(tab);
        Ok(())
    }
    pub fn last_closed(&self) -> Result<Option<ClosedTab>> {
        Ok(self
            .0
            .lock()
            .map_err(|_| TabError::Registry)?
            .closed
            .back()
            .cloned())
    }
    pub fn consume_closed(&self, expected: &ClosedTab) -> Result<bool> {
        let mut state = self.0.lock().map_err(|_| TabError::Registry)?;
        if state.closed.back() != Some(expected) {
            return Ok(false);
        }
        state.closed.pop_back();
        Ok(true)
    }
    pub fn clear_history(&self) -> Result<()> {
        self.0
            .lock()
            .map_err(|_| TabError::Registry)?
            .closed
            .clear();
        Ok(())
    }
}
fn chrome_group(url: &str) -> Option<&str> {
    let group = url.strip_prefix("chrome://")?.split('/').next()?;
    matches!(group, "settings" | "extensions").then_some(group)
}
pub struct Activity {
    tabs: Tabs,
    id: String,
}
impl Drop for Activity {
    fn drop(&mut self) {
        if let Ok(mut state) = self.tabs.0.lock() {
            if self.id.is_empty() {
                state.all_busy = state.all_busy.saturating_sub(1);
            } else if let Some(tab) = state.tabs.get_mut(&self.id) {
                tab.busy = tab.busy.saturating_sub(1);
                tab.last_used = Instant::now();
            }
        }
    }
}
pub struct Reservation(Tabs);
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.reserved = state.reserved.saturating_sub(1);
        }
    }
}
pub struct CloseLease {
    tabs: Tabs,
    id: String,
    finished: bool,
}
impl CloseLease {
    pub fn id(&self) -> &str {
        &self.id
    }
    /// Commit only after Chromium confirms the close.
    pub fn commit(mut self) -> Result<()> {
        let mut state = self.tabs.0.lock().map_err(|_| TabError::Registry)?;
        state.tabs.remove(&self.id);
        for id in state.operators.values_mut() {
            if id == &self.id {
                id.clear();
            }
        }
        self.finished = true;
        Ok(())
    }
}
impl Drop for CloseLease {
    fn drop(&mut self) {
        if !self.finished
            && let Ok(mut state) = self.tabs.0.lock()
            && let Some(tab) = state.tabs.get_mut(&self.id)
        {
            tab.closing = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn target(id: &str, url: &str) -> TargetInfo {
        TargetInfo {
            target_id: id.into(),
            kind: "page".into(),
            title: "test title".into(),
            url: url.into(),
            browser_context_id: None,
        }
    }
    fn tabs_with_private_context() -> Tabs {
        let tabs = Tabs::default();
        let mut hidden = target("private", "https://private.example");
        hidden.browser_context_id = Some("private-context".into());
        tabs.refresh(
            vec![target("main", "https://test.example"), hidden],
            &BTreeSet::from(["private-context".into()]),
        )
        .unwrap();
        tabs
    }

    #[test]
    fn locked_tabs_and_incognito_targets_are_not_exposed() {
        let tabs = tabs_with_private_context();
        let mut policy = Policy::default();
        policy.blocked_target_ids.insert("main".into());
        let items = tabs.summaries(&policy, false).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["url"], "");
        assert_eq!(items[0]["title"], "");
        assert_eq!(items[0]["locked"], true);
        assert_eq!(
            tabs.summaries(&policy, true).unwrap()[0]["url"],
            "https://test.example"
        );
    }
    fn guarded_tabs() -> Tabs {
        let tabs = Tabs::default();
        tabs.refresh(
            vec![
                target("a", "https://a.example"),
                target("b", "https://b.example"),
                target("c", "https://c.example"),
            ],
            &BTreeSet::new(),
        )
        .unwrap();
        tabs.operator_acquire("operator").unwrap();
        tabs.operator_select("operator", "a").unwrap();
        tabs
    }

    #[test]
    fn idle_close_is_atomic_and_protects_active_and_selected_tabs() {
        let tabs = guarded_tabs();
        let busy = tabs.acquire("b").unwrap();
        let policy = TabPolicy::default();
        let now = Instant::now() + Duration::from_secs(301);
        let mut candidates = tabs.idle_candidates(&policy, now).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].id(), "c");
        assert!(matches!(tabs.acquire("c"), Err(TabError::Closing)));
        drop(candidates.pop());
        assert!(tabs.acquire("c").is_ok());
        drop(busy);
    }

    #[test]
    fn global_activity_lease_blocks_idle_cleanup_until_released() {
        let tabs = guarded_tabs();
        let now = Instant::now() + Duration::from_secs(301);
        let global = tabs.acquire("").unwrap();
        assert!(
            tabs.idle_candidates(&TabPolicy::default(), now)
                .unwrap()
                .is_empty()
        );
        drop(global);
        for candidate in tabs.idle_candidates(&TabPolicy::default(), now).unwrap() {
            candidate.commit().unwrap();
        }
        assert_eq!(tabs.summaries(&Policy::default(), false).unwrap().len(), 1);
    }
    #[test]
    fn capacity_and_closed_history_are_bounded() {
        let tabs = Tabs::default();
        let policy = TabPolicy {
            max_tabs: 1,
            ..TabPolicy::default()
        };
        let reservation = tabs.reserve(&policy).unwrap();
        assert!(matches!(tabs.reserve(&policy), Err(TabError::Limit(1))));
        drop(reservation);
        assert!(tabs.reserve(&policy).is_ok());
    }

    #[test]
    fn recently_closed_tab_history_has_a_strict_fixed_budget() {
        let tabs = Tabs::default();
        for index in 0..22 {
            tabs.record_closed(ClosedTab {
                url: format!("https://example.test/{index}"),
                label: "fixture".into(),
                agent_access: false,
            })
            .unwrap();
        }
        let last = tabs.last_closed().unwrap().unwrap();
        assert!(last.url.ends_with("/21"));
        assert!(tabs.consume_closed(&last).unwrap());
        for _ in 0..19 {
            let last = tabs.last_closed().unwrap().unwrap();
            assert!(tabs.consume_closed(&last).unwrap());
        }
        assert!(tabs.last_closed().unwrap().is_none());
    }
}
