//! Shared Grafana catalog/admission contract. Persistence stays with the
//! current policy owner; neither client preferences nor provider selection
//! are authorization. The native Hand validates this projection against
//! its actual registered tool metadata and upstream inventory.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::LazyLock};

fn is_false(value: &bool) -> bool {
    !*value
}

pub const CORE: &[&str] = &[
    "Alerting",
    "Connection",
    "Dashboard",
    "Datasources",
    "Navigation",
    "Prometheus",
    "RunPanelQuery",
    "Search",
];
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRule {
    pub name: String,
    pub category: String,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_any_tools: Vec<String>,
}
static CATALOG: LazyLock<Vec<ToolRule>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("catalog.json")).expect("checked Grafana catalog")
});
pub fn catalog() -> &'static [ToolRule] {
    &CATALOG
}
pub fn rule(name: &str) -> Option<&'static ToolRule> {
    catalog().iter().find(|r| r.name == name)
}
pub fn categories() -> Vec<&'static str> {
    let mut result = catalog()
        .iter()
        .map(|r| r.category.as_str())
        .collect::<Vec<_>>();
    result.sort_unstable();
    result.dedup();
    result
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WritePermission {
    Deny,
    Ask,
    Allow,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub enabled_categories: Vec<String>,
    pub writes_enabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ask_for_write_permission: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub write_permissions: BTreeMap<String, WritePermission>,
    pub revision: i32,
    // Empty exclusions keep the old wire shape. New callers accept the old
    // policy; an old Hand must not ignore a nonempty deny list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_tools: Vec<String>,
}
impl Policy {
    pub fn normalized(mut self) -> Result<Self, &'static str> {
        if self.writes_enabled && self.ask_for_write_permission {
            return Err("conflicting Grafana write permissions");
        }
        if self.revision < 1 || self.revision == i32::MAX {
            return Err("revision");
        }
        let categories = categories();
        if self
            .enabled_categories
            .iter()
            .any(|c| !categories.contains(&c.as_str()))
        {
            return Err("enabled_categories");
        }
        self.enabled_categories.sort();
        if self.enabled_categories.windows(2).any(|p| p[0] == p[1]) {
            return Err("duplicate Grafana categories");
        }
        if self.disabled_tools.iter().any(|n| rule(n).is_none()) {
            return Err("disabled_tools");
        }
        if self
            .write_permissions
            .iter()
            .any(|(name, _)| rule(name).is_none_or(|tool| tool.read_only))
        {
            return Err("invalid per-tool Grafana write permissions");
        }
        self.disabled_tools.sort();
        if self.disabled_tools.windows(2).any(|p| p[0] == p[1]) {
            return Err("duplicate Grafana tools");
        }
        Ok(self)
    }
    pub fn enabled(&self, category: &str) -> bool {
        self.enabled_categories.iter().any(|c| c == category)
    }
    /// Visibility is a MODULE decision, independent of write authorization.
    /// Per-tool write rules never suppress discoverability.
    pub fn publishes_name(&self, name: &str) -> bool {
        rule(name).is_some_and(|r| self.enabled(&r.category))
    }
    pub fn write_permission(&self, name: &str) -> WritePermission {
        self.write_permissions
            .get(name)
            .copied()
            .unwrap_or_else(|| {
                if self.writes_enabled {
                    WritePermission::Allow
                } else if self.ask_for_write_permission {
                    WritePermission::Ask
                } else {
                    WritePermission::Deny
                }
            })
    }
    fn direct_permission(&self, r: &ToolRule) -> bool {
        self.publishes_name(&r.name)
            && !self.disabled_tools.contains(&r.name)
            && (r.read_only || self.write_permission(&r.name) == WritePermission::Allow)
    }
    fn dependencies_allow(&self, r: &ToolRule) -> bool {
        r.requires_categories.iter().all(|c| self.enabled(c))
            && (r.requires_any_tools.is_empty()
                || r.requires_any_tools
                    .iter()
                    .any(|name| rule(name).is_some_and(|dep| self.direct_permission(dep))))
    }
    pub fn allows_name(&self, name: &str) -> bool {
        rule(name).is_some_and(|r| self.direct_permission(r) && self.dependencies_allow(r))
    }
    pub fn can_request_approval(&self, name: &str) -> bool {
        rule(name).is_some_and(|r| {
            self.publishes_name(name)
                && !self.disabled_tools.contains(&r.name)
                && !r.read_only
                && self.write_permission(name) == WritePermission::Ask
                && self.dependencies_allow(r)
        })
    }
    pub fn published_tools(&self) -> Vec<&'static str> {
        catalog()
            .iter()
            .filter(|r| self.publishes_name(&r.name))
            .map(|r| r.name.as_str())
            .collect()
    }
    pub fn effective_tools(&self) -> Vec<&'static str> {
        catalog()
            .iter()
            .filter(|r| self.allows_name(&r.name))
            .map(|r| r.name.as_str())
            .collect()
    }
}
pub const MANAGEMENT_PATH: &str = "/private/grafana/tool-policy";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyUpdate {
    pub enabled_categories: Vec<String>,
    pub writes_enabled: bool,
    #[serde(default)]
    pub ask_for_write_permission: Option<bool>,
    #[serde(default)]
    pub write_permissions: Option<BTreeMap<String, WritePermission>>,
    pub revision: i32,
    // Older clients may omit this field. Omission preserves exclusions.
    pub disabled_tools: Option<Vec<String>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateError {
    Invalid,
    Conflict,
}
impl PolicyUpdate {
    pub fn apply(self, current: &Policy) -> Result<Policy, UpdateError> {
        if self.revision != current.revision {
            return Err(UpdateError::Conflict);
        }
        let revision = current
            .revision
            .checked_add(1)
            .ok_or(UpdateError::Invalid)?;
        Policy {
            enabled_categories: self.enabled_categories,
            writes_enabled: self.writes_enabled,
            ask_for_write_permission: if self.writes_enabled {
                false
            } else {
                self.ask_for_write_permission
                    .unwrap_or(current.ask_for_write_permission)
            },
            revision,
            write_permissions: self
                .write_permissions
                .unwrap_or_else(|| current.write_permissions.clone()),
            disabled_tools: self
                .disabled_tools
                .unwrap_or_else(|| current.disabled_tools.clone()),
        }
        .normalized()
        .map_err(|_| UpdateError::Invalid)
    }
}
impl Policy {
    pub fn core_read_only() -> Self {
        Self {
            enabled_categories: CORE.iter().map(|s| s.to_string()).collect(),
            writes_enabled: false,
            ask_for_write_permission: false,
            write_permissions: BTreeMap::new(),
            revision: 1,
            disabled_tools: vec![],
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub enabled_categories: Vec<String>,
    pub writes_enabled: bool,
    pub ask_for_write_permission: bool,
    pub published_tools: Vec<String>,
    pub write_permissions: BTreeMap<String, WritePermission>,
    pub revision: i32,
    pub disabled_tools: Vec<String>,
    pub available_categories: Vec<String>,
    pub core_categories: Vec<String>,
    pub available_tools: Vec<ToolRule>,
    pub effective_tools: Vec<String>,
}
impl Snapshot {
    pub fn from_policy(policy: Policy) -> Self {
        let published_tools = policy
            .published_tools()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let effective_tools = policy
            .effective_tools()
            .into_iter()
            .map(str::to_owned)
            .collect();
        Self {
            enabled_categories: policy.enabled_categories,
            writes_enabled: policy.writes_enabled,
            ask_for_write_permission: policy.ask_for_write_permission,
            published_tools,
            write_permissions: policy.write_permissions,
            revision: policy.revision,
            disabled_tools: policy.disabled_tools,
            effective_tools,
            available_categories: categories().into_iter().map(str::to_owned).collect(),
            core_categories: CORE.iter().map(|s| s.to_string()).collect(),
            available_tools: catalog().to_vec(),
        }
    }
    pub fn validate(self) -> Result<Self, &'static str> {
        use std::collections::{BTreeMap, BTreeSet};
        if self.revision < 1
            || self.available_tools.len() > 1024
            || self.available_categories.len() > 128
            || self.effective_tools.len() > self.available_tools.len()
            || self.published_tools.len() > self.available_tools.len()
        {
            return Err("invalid Grafana snapshot");
        }
        let cats = self.available_categories.iter().collect::<BTreeSet<_>>();
        let by_name = self
            .available_tools
            .iter()
            .map(|r| (&r.name, r))
            .collect::<BTreeMap<_, _>>();
        if cats.len() != self.available_categories.len()
            || by_name.len() != self.available_tools.len()
            || self.core_categories.iter().any(|c| !cats.contains(c))
            || self.enabled_categories.iter().any(|c| !cats.contains(c))
            || self.disabled_tools.iter().any(|n| !by_name.contains_key(n))
            || self.available_tools.iter().any(|r| {
                !cats.contains(&r.category)
                    || r.requires_categories.iter().any(|c| !cats.contains(c))
                    || r.requires_any_tools
                        .iter()
                        .any(|n| !by_name.contains_key(n))
            })
        {
            return Err("invalid Grafana snapshot inventory");
        }
        let policy = Policy {
            enabled_categories: self.enabled_categories.clone(),
            writes_enabled: self.writes_enabled,
            ask_for_write_permission: self.ask_for_write_permission,
            write_permissions: self.write_permissions.clone(),
            revision: self.revision,
            disabled_tools: self.disabled_tools.clone(),
        }
        .normalized()
        .map_err(|_| "invalid Grafana policy")?;
        let published_expected = policy
            .published_tools()
            .into_iter()
            .collect::<BTreeSet<_>>();
        let advertised = self
            .published_tools
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if advertised != published_expected || advertised.len() != self.published_tools.len() {
            return Err("invalid published Grafana modules");
        }
        let effective_expected = policy
            .effective_tools()
            .into_iter()
            .collect::<BTreeSet<_>>();
        let effective = self
            .effective_tools
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if effective != effective_expected || effective.len() != self.effective_tools.len() {
            return Err("invalid effective Grafana permissions");
        }
        Ok(self)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn core() -> Policy {
        Policy {
            enabled_categories: CORE.iter().map(|s| s.to_string()).collect(),
            writes_enabled: false,
            ask_for_write_permission: false,
            write_permissions: BTreeMap::new(),
            revision: 1,
            disabled_tools: vec![],
        }
    }
    #[test]
    fn exact_inventory_and_core() {
        assert_eq!(catalog().len(), 145);
        assert_eq!(categories().len(), 38);
        assert!(catalog().windows(2).all(|p| p[0].name < p[1].name));
        assert_eq!(core().effective_tools().len(), 24);
        assert!(core().allows_name("grafana_query_prometheus"));
        assert!(!core().allows_name("grafana_query_loki_logs"));
        assert!(!core().allows_name("grafana_update_dashboard"));
    }
    #[test]
    fn exclusions_and_dependencies_never_broaden_authority() {
        let mut p = core();
        p.disabled_tools.push("grafana_query_prometheus".into());
        assert!(!p.allows_name("grafana_query_prometheus"));
        assert!(!p.allows_name("grafana_run_panel_query"));
        p.enabled_categories
            .extend(["Loki".into(), "Rendering".into()]);
        assert!(p.allows_name("grafana_run_panel_query"));
        assert!(p.allows_name("grafana_render_grafana_app"));
        p.disabled_tools.push("grafana_query_loki_logs".into());
        assert!(!p.allows_name("grafana_run_panel_query"));
        assert!(!p.allows_name("grafana_render_grafana_app"));
        p.writes_enabled = true;
        assert!(!p.allows_name("grafana_query_prometheus"));
        assert!(!p.allows_name("unknown"));
    }
    #[test]
    fn module_visibility_independent_of_all_write_decisions() {
        let mut policy = core();
        assert_eq!(policy.published_tools().len(), 31); // current fixture: 24 reads, 7 writes
        assert_eq!(policy.effective_tools().len(), 24);
        assert!(policy.publishes_name("grafana_update_dashboard"));
        assert!(!policy.allows_name("grafana_update_dashboard"));
        assert!(!policy.publishes_name("grafana_query_loki_logs"));
        policy.ask_for_write_permission = true;
        assert_eq!(policy.published_tools().len(), 31);
        assert!(policy.can_request_approval("grafana_update_dashboard"));
        assert!(policy.can_request_approval("grafana_alerting_rules_write"));
        policy
            .write_permissions
            .insert("grafana_update_dashboard".into(), WritePermission::Deny);
        assert!(policy.publishes_name("grafana_update_dashboard"));
        assert!(!policy.can_request_approval("grafana_update_dashboard"));
        policy
            .write_permissions
            .insert("grafana_update_dashboard".into(), WritePermission::Allow);
        assert!(policy.allows_name("grafana_update_dashboard"));
        assert_eq!(policy.published_tools().len(), 31);
        policy.enabled_categories.retain(|c| c != "Dashboard");
        assert!(!policy.publishes_name("grafana_update_dashboard"));
        assert!(!policy.publishes_name("grafana_get_dashboard_by_uid"));
        assert!(policy.publishes_name("grafana_query_prometheus"));
        assert!(Snapshot::from_policy(policy).validate().is_ok());
    }
    #[test]
    fn module_changes_use_catalog_metadata_not_fixed_public_tool_names() {
        let mut policy = core();
        policy.enabled_categories.push("Loki".into());
        assert!(policy.publishes_name("grafana_query_loki_logs"));
        policy.disabled_tools.push("grafana_query_loki_logs".into());
        assert!(policy.publishes_name("grafana_query_loki_logs"));
        assert!(!policy.allows_name("grafana_query_loki_logs"));
        assert!(
            policy
                .published_tools()
                .iter()
                .all(|n| rule(n).is_some_and(|r| policy.enabled(&r.category)))
        );
    }

    #[test]
    fn legacy_wire_and_rejected_policy() {
        let mut p:Policy=serde_json::from_value(serde_json::json!({"enabled_categories":["Prometheus"],"writes_enabled":false,"revision":3})).unwrap();
        assert!(p.disabled_tools.is_empty());
        assert!(
            serde_json::to_value(&p)
                .unwrap()
                .get("disabled_tools")
                .is_none()
        );
        p.disabled_tools.push("grafana_query_prometheus".into());
        assert!(
            serde_json::to_value(&p)
                .unwrap()
                .get("disabled_tools")
                .is_some()
        );
        p.disabled_tools.push("unknown".into());
        assert!(p.normalized().is_err());
    }
}
