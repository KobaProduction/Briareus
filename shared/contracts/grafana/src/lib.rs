//! Shared Grafana catalog/admission contract. Persistence stays with the
//! current policy owner; neither client preferences nor provider selection
//! are authorization. The native Hand validates this projection against
//! its actual registered tool metadata and upstream inventory.
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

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
    pub writes_enabled: bool,
    pub revision: i32,
    // Empty exclusions keep the old wire shape. New callers accept the old
    // policy; an old Hand must not ignore a nonempty deny list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_tools: Vec<String>,
}
impl Policy {
    pub fn normalized(mut self) -> Result<Self, &'static str> {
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
        self.disabled_tools.sort();
        if self.disabled_tools.windows(2).any(|p| p[0] == p[1]) {
            return Err("duplicate Grafana tools");
        }
        Ok(self)
    }
    pub fn enabled(&self, category: &str) -> bool {
        self.enabled_categories.iter().any(|c| c == category)
    }
    fn base_allows(&self, r: &ToolRule) -> bool {
        self.enabled(&r.category)
            && (self.writes_enabled || r.read_only)
            && !self.disabled_tools.contains(&r.name)
    }
    pub fn allows_name(&self, name: &str) -> bool {
        rule(name).is_some_and(|r| {
            self.base_allows(r)
                && r.requires_categories.iter().all(|c| self.enabled(c))
                && (r.requires_any_tools.is_empty()
                    || r.requires_any_tools
                        .iter()
                        .any(|n| rule(n).is_some_and(|dep| self.base_allows(dep))))
        })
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
            revision,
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
    pub revision: i32,
    pub disabled_tools: Vec<String>,
    pub available_categories: Vec<String>,
    pub core_categories: Vec<String>,
    pub available_tools: Vec<ToolRule>,
    pub effective_tools: Vec<String>,
}
impl Snapshot {
    pub fn from_policy(policy: Policy) -> Self {
        let effective_tools = policy
            .effective_tools()
            .into_iter()
            .map(str::to_owned)
            .collect();
        Self {
            enabled_categories: policy.enabled_categories,
            writes_enabled: policy.writes_enabled,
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
        let base = |r: &ToolRule| {
            self.enabled_categories.contains(&r.category)
                && (self.writes_enabled || r.read_only)
                && !self.disabled_tools.contains(&r.name)
        };
        let expected = self
            .available_tools
            .iter()
            .filter(|r| {
                base(r)
                    && r.requires_categories
                        .iter()
                        .all(|c| self.enabled_categories.contains(c))
                    && (r.requires_any_tools.is_empty()
                        || r.requires_any_tools
                            .iter()
                            .any(|n| by_name.get(n).is_some_and(|d| base(d))))
            })
            .map(|r| &r.name)
            .collect::<BTreeSet<_>>();
        let actual = self.effective_tools.iter().collect::<BTreeSet<_>>();
        if expected != actual || actual.len() != self.effective_tools.len() {
            return Err("invalid effective Grafana catalog");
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
