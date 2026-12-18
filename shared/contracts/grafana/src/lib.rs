//! Shared Grafana catalog/admission contract. Persistence stays with the
//! current policy owner; neither client preferences nor provider selection
//! are authorization. The native Hand validates this projection against
//! its actual registered tool metadata and upstream inventory.
pub use briareus_tool_permissions::Permission as WritePermission;
use briareus_tool_permissions::{ToolAccess, effective_permission};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

fn default_inline_minutes() -> u16 {
    60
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
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub enabled_categories: Vec<String>,
    /// Default for writes without a per-tool override.
    pub default_write_permission: WritePermission,
    /// Optional agent chat-level confirmation; never a server grant.
    pub inline_approval_enabled: bool,
    pub inline_approval_minutes: u16,
    pub write_permissions: BTreeMap<String, WritePermission>,
    pub revision: i32,
    pub disabled_tools: Vec<String>,
}
impl Policy {
    pub fn normalized(mut self) -> Result<Self, &'static str> {
        self.validate_policy_bounds()?;
        self.normalize_enabled_categories()?;
        self.validate_configured_tools()?;
        self.disabled_tools.sort();
        if self.disabled_tools.windows(2).any(|p| p[0] == p[1]) {
            return Err("duplicate Grafana tools");
        }
        Ok(self)
    }

    fn validate_policy_bounds(&self) -> Result<(), &'static str> {
        if !(5..=60).contains(&self.inline_approval_minutes) {
            return Err("Grafana inline approval duration must be 5–60 minutes");
        }
        if self.revision < 1 || self.revision == i32::MAX {
            return Err("revision");
        }
        Ok(())
    }

    fn normalize_enabled_categories(&mut self) -> Result<(), &'static str> {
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
        Ok(())
    }

    fn validate_configured_tools(&self) -> Result<(), &'static str> {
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
        Ok(())
    }

    pub fn enabled(&self, category: &str) -> bool {
        self.enabled_categories.iter().any(|c| c == category)
    }
    /// Visibility is a MODULE decision, independent of write authorization.
    /// Per-tool write rules never suppress discoverability.
    pub fn publishes_name(&self, name: &str) -> bool {
        rule(name).is_some_and(|r| self.access(r, true).discoverable())
    }
    pub fn write_permission(&self, name: &str) -> WritePermission {
        effective_permission(name, self.default_write_permission, &self.write_permissions)
    }
    fn access(&self, r: &ToolRule, dependencies_satisfied: bool) -> ToolAccess {
        ToolAccess {
            module_enabled: self.enabled(&r.category),
            tool_enabled: !self.disabled_tools.contains(&r.name),
            dependencies_satisfied,
            permission: if r.read_only {
                WritePermission::Allow
            } else {
                self.write_permission(&r.name)
            },
        }
    }
    fn direct_permission(&self, r: &ToolRule) -> bool {
        self.access(r, true).executes_directly()
    }
    fn dependencies_allow(&self, r: &ToolRule) -> bool {
        r.requires_categories.iter().all(|c| self.enabled(c))
            && (r.requires_any_tools.is_empty()
                || r.requires_any_tools
                    .iter()
                    .any(|name| rule(name).is_some_and(|dep| self.direct_permission(dep))))
    }
    pub fn allows_name(&self, name: &str) -> bool {
        rule(name).is_some_and(|r| {
            self.access(r, self.dependencies_allow(r))
                .executes_directly()
        })
    }
    pub fn can_request_approval(&self, name: &str) -> bool {
        rule(name).is_some_and(|r| {
            self.access(r, self.dependencies_allow(r))
                .requires_approval()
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
    pub default_write_permission: WritePermission,
    pub inline_approval_enabled: bool,
    pub inline_approval_minutes: u16,
    pub write_permissions: BTreeMap<String, WritePermission>,
    pub revision: i32,
    pub disabled_tools: Vec<String>,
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
            default_write_permission: self.default_write_permission,
            inline_approval_enabled: self.inline_approval_enabled,
            inline_approval_minutes: self.inline_approval_minutes,
            write_permissions: self.write_permissions,
            revision,
            disabled_tools: self.disabled_tools,
        }
        .normalized()
        .map_err(|_| UpdateError::Invalid)
    }
}
impl From<&Policy> for PolicyUpdate {
    fn from(policy: &Policy) -> Self {
        Self {
            enabled_categories: policy.enabled_categories.clone(),
            default_write_permission: policy.default_write_permission,
            inline_approval_enabled: policy.inline_approval_enabled,
            inline_approval_minutes: policy.inline_approval_minutes,
            write_permissions: policy.write_permissions.clone(),
            revision: policy.revision,
            disabled_tools: policy.disabled_tools.clone(),
        }
    }
}

impl Policy {
    pub fn core_read_only() -> Self {
        Self {
            enabled_categories: CORE.iter().map(|s| s.to_string()).collect(),
            default_write_permission: WritePermission::Deny,
            inline_approval_enabled: false,
            inline_approval_minutes: default_inline_minutes(),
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
    pub default_write_permission: WritePermission,
    pub inline_approval_enabled: bool,
    pub inline_approval_minutes: u16,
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
        let published_tools = owned_names(policy.published_tools());
        let effective_tools = owned_names(policy.effective_tools());
        Self {
            enabled_categories: policy.enabled_categories,
            default_write_permission: policy.default_write_permission,
            inline_approval_enabled: policy.inline_approval_enabled,
            inline_approval_minutes: policy.inline_approval_minutes,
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
        self.validate_snapshot_bounds()?;
        self.validate_snapshot_inventory()?;
        let policy = self.normalized_snapshot_policy()?;
        validate_projections(&policy, &self.published_tools, &self.effective_tools)?;
        Ok(self)
    }

    fn validate_snapshot_bounds(&self) -> Result<(), &'static str> {
        if self.revision < 1
            || self.available_tools.len() > 1024
            || self.available_categories.len() > 128
            || self.effective_tools.len() > self.available_tools.len()
            || self.published_tools.len() > self.available_tools.len()
        {
            return Err("invalid Grafana snapshot");
        }
        Ok(())
    }

    fn validate_snapshot_inventory(&self) -> Result<(), &'static str> {
        let cats = self.available_categories.iter().collect::<BTreeSet<_>>();
        let by_name = tool_index(&self.available_tools);
        if cats.len() != self.available_categories.len()
            || by_name.len() != self.available_tools.len()
            || self.core_categories.iter().any(|c| !cats.contains(c))
            || self.enabled_categories.iter().any(|c| !cats.contains(c))
            || self.disabled_tools.iter().any(|n| !by_name.contains_key(n))
            || self
                .available_tools
                .iter()
                .any(|r| unknown_rule_reference(r, &cats, &by_name))
        {
            return Err("invalid Grafana snapshot inventory");
        }
        Ok(())
    }

    fn normalized_snapshot_policy(&self) -> Result<Policy, &'static str> {
        Policy {
            enabled_categories: self.enabled_categories.clone(),
            default_write_permission: self.default_write_permission,
            inline_approval_enabled: self.inline_approval_enabled,
            inline_approval_minutes: self.inline_approval_minutes,
            write_permissions: self.write_permissions.clone(),
            revision: self.revision,
            disabled_tools: self.disabled_tools.clone(),
        }
        .normalized()
        .map_err(|_| "invalid Grafana policy")
    }
}

fn owned_names(names: Vec<&str>) -> Vec<String> {
    names.into_iter().map(str::to_owned).collect()
}

fn tool_index(rules: &[ToolRule]) -> BTreeMap<&String, &ToolRule> {
    rules.iter().map(|r| (&r.name, r)).collect()
}

fn unknown_rule_reference(
    rule: &ToolRule,
    cats: &BTreeSet<&String>,
    by_name: &BTreeMap<&String, &ToolRule>,
) -> bool {
    !cats.contains(&rule.category)
        || rule.requires_categories.iter().any(|c| !cats.contains(c))
        || rule
            .requires_any_tools
            .iter()
            .any(|n| !by_name.contains_key(n))
}

fn validate_projections(
    policy: &Policy,
    published: &[String],
    effective: &[String],
) -> Result<(), &'static str> {
    if !same_names(policy.published_tools(), published) {
        return Err("invalid published Grafana modules");
    }
    if !same_names(policy.effective_tools(), effective) {
        return Err("invalid effective Grafana permissions");
    }
    Ok(())
}

fn same_names(expected: Vec<&str>, actual: &[String]) -> bool {
    let expected = expected.into_iter().collect::<BTreeSet<_>>();
    let claimed = actual.iter().map(String::as_str).collect::<BTreeSet<_>>();
    claimed == expected && claimed.len() == actual.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn core() -> Policy {
        Policy {
            enabled_categories: CORE.iter().map(|s| s.to_string()).collect(),
            default_write_permission: WritePermission::Deny,
            inline_approval_enabled: false,
            inline_approval_minutes: default_inline_minutes(),
            write_permissions: BTreeMap::new(),
            revision: 1,
            disabled_tools: vec![],
        }
    }
    #[test]
    fn exact_inventory_and_core() {
        assert_eq!(catalog().len(), 149);
        assert_eq!(categories().len(), 38);
        assert!(catalog().windows(2).all(|p| p[0].name < p[1].name));
        assert_eq!(core().effective_tools().len(), 26);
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
        p.default_write_permission = WritePermission::Allow;
        assert!(!p.allows_name("grafana_query_prometheus"));
        assert!(!p.allows_name("unknown"));
    }
    #[test]
    fn module_visibility_independent_of_all_write_decisions() {
        let mut policy = core();
        assert_default_module_visibility(&policy);
        assert_write_overrides_do_not_hide_module(&mut policy);
        policy.enabled_categories.retain(|c| c != "Dashboard");
        assert!(!policy.publishes_name("grafana_update_dashboard"));
        assert!(!policy.publishes_name("grafana_get_dashboard_by_uid"));
        assert!(policy.publishes_name("grafana_query_prometheus"));
        assert!(Snapshot::from_policy(policy).validate().is_ok());
    }

    fn assert_default_module_visibility(policy: &Policy) {
        assert_eq!(policy.published_tools().len(), 35); // current fixture: 26 reads, 9 writes
        assert_eq!(policy.effective_tools().len(), 26);
        assert!(policy.publishes_name("grafana_update_dashboard"));
        assert!(!policy.allows_name("grafana_update_dashboard"));
        assert!(!policy.publishes_name("grafana_query_loki_logs"));
    }

    fn assert_write_overrides_do_not_hide_module(policy: &mut Policy) {
        policy.default_write_permission = WritePermission::Ask;
        assert_eq!(policy.published_tools().len(), 35);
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
        assert_eq!(policy.published_tools().len(), 35);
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
    fn inline_write_policy_is_opt_in_bounded_and_never_admits_writes() {
        let p = core();
        assert!(!p.inline_approval_enabled);
        assert_eq!(p.inline_approval_minutes, 60);
        let asks = inline_ask_fixture(&p);
        let saved = Snapshot::from_policy(asks.clone()).validate().unwrap();
        assert!(saved.inline_approval_enabled);
        assert_eq!(saved.inline_approval_minutes, 60);
        let reverted = revert_inline_ask_fixture(&asks);
        assert!(!reverted.inline_approval_enabled);
        assert_eq!(reverted.inline_approval_minutes, 30);
        assert_eq!(reverted.revision, asks.revision + 1);
        assert!(!reverted.allows_name("grafana_update_dashboard"));
        let mut invalid = p.clone();
        invalid.inline_approval_minutes = 120;
        assert!(invalid.normalized().is_err());
    }

    fn inline_ask_fixture(p: &Policy) -> Policy {
        let mut asks = p.clone();
        asks.default_write_permission = WritePermission::Ask;
        asks.inline_approval_enabled = true;
        asks.inline_approval_minutes = 60;
        assert!(asks.can_request_approval("grafana_update_dashboard"));
        assert!(!asks.allows_name("grafana_update_dashboard"));
        assert!(asks.allows_name("grafana_query_prometheus"));
        assert!(asks.allows_name("grafana_get_dashboard_by_uid"));
        asks
    }

    fn revert_inline_ask_fixture(asks: &Policy) -> Policy {
        let change = PolicyUpdate {
            enabled_categories: asks.enabled_categories.clone(),
            default_write_permission: WritePermission::Ask,
            inline_approval_enabled: false,
            inline_approval_minutes: 30,
            write_permissions: asks.write_permissions.clone(),
            revision: asks.revision,
            disabled_tools: asks.disabled_tools.clone(),
        };
        change.apply(asks).unwrap()
    }

    #[test]
    fn legacy_and_partial_policy_payloads_are_rejected() {
        let p = core();
        let value = serde_json::to_value(&p).unwrap();
        assert_eq!(value["default_write_permission"], "deny");
        assert_eq!(value["disabled_tools"], serde_json::json!([]));
        assert_eq!(value["write_permissions"], serde_json::json!({}));
        assert_policy_wire_rejects_old_shapes(&value);
        let mut invalid = p.clone();
        invalid.disabled_tools.push("unknown".into());
        assert!(invalid.normalized().is_err());
    }

    fn assert_policy_wire_rejects_old_shapes(value: &serde_json::Value) {
        let required = [
            "default_write_permission",
            "disabled_tools",
            "inline_approval_enabled",
            "inline_approval_minutes",
            "write_permissions",
        ];
        assert_wire_fields_required::<Policy>(value, &required);
        let mut old = value.clone();
        old["writes_enabled"] = serde_json::json!(true);
        assert!(serde_json::from_value::<Policy>(old).is_err());
        let mut old = value.clone();
        old["ask_for_write_permission"] = serde_json::json!(true);
        assert!(serde_json::from_value::<Policy>(old).is_err());
    }

    fn assert_wire_fields_required<T: serde::de::DeserializeOwned>(
        value: &serde_json::Value,
        required: &[&str],
    ) {
        for field in required {
            let mut partial = value.clone();
            partial.as_object_mut().unwrap().remove(*field);
            assert!(serde_json::from_value::<T>(partial).is_err(), "{field}");
        }
    }

    #[test]
    fn policy_update_requires_complete_current_contract() {
        let p = core();
        let update = policy_update_fixture(&p);
        let value = serde_json::to_value(&update).unwrap();
        assert_update_rejects_old_shapes(value);
        let current = update.apply(&p).unwrap();
        assert_eq!(current.default_write_permission, WritePermission::Ask);
        assert!(current.inline_approval_enabled);
        assert_eq!(current.revision, p.revision + 1);
    }

    fn policy_update_fixture(p: &Policy) -> PolicyUpdate {
        PolicyUpdate {
            enabled_categories: p.enabled_categories.clone(),
            default_write_permission: WritePermission::Ask,
            inline_approval_enabled: true,
            inline_approval_minutes: 30,
            write_permissions: BTreeMap::new(),
            revision: p.revision,
            disabled_tools: vec![],
        }
    }

    fn assert_update_rejects_old_shapes(mut value: serde_json::Value) {
        let required = [
            "enabled_categories",
            "default_write_permission",
            "inline_approval_enabled",
            "inline_approval_minutes",
            "write_permissions",
            "disabled_tools",
            "revision",
        ];
        assert_wire_fields_required::<PolicyUpdate>(&value, &required);
        value["writes_enabled"] = serde_json::json!(true);
        assert!(serde_json::from_value::<PolicyUpdate>(value).is_err());
    }

    #[test]
    fn invalid_policy_preserves_error_precedence() {
        let mut policy = core();
        policy.inline_approval_minutes = 0;
        policy.revision = 0;
        policy.enabled_categories = vec!["unknown".into()];
        assert_eq!(
            policy.clone().normalized().unwrap_err(),
            "Grafana inline approval duration must be 5–60 minutes"
        );
        policy.inline_approval_minutes = 60;
        assert_eq!(policy.clone().normalized().unwrap_err(), "revision");
        policy.revision = 1;
        assert_eq!(policy.normalized().unwrap_err(), "enabled_categories");
    }

    #[test]
    fn inconsistent_projection_remains_fail_closed_in_original_order() {
        let mut snapshot = Snapshot::from_policy(core());
        snapshot
            .published_tools
            .push("grafana_update_dashboard".into());
        snapshot
            .effective_tools
            .push("grafana_update_dashboard".into());
        assert_eq!(
            snapshot.clone().validate().unwrap_err(),
            "invalid published Grafana modules"
        );
        snapshot.published_tools.pop();
        assert_eq!(
            snapshot.validate().unwrap_err(),
            "invalid effective Grafana permissions"
        );
    }
}
