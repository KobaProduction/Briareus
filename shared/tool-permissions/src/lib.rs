//! Reusable tool-level execution policy for independent MCP Hands.
//!
//! The owning Hand supplies the effective permission and its current module,
//! tool and dependency state at each invocation. Discovery and execution are
//! intentionally separate: Deny and Ask remain discoverable in enabled modules.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    #[default]
    Deny,
    Ask,
    Allow,
}

/// Resolve a granular tool override against the owning Hand's default mode.
/// No UI or client assertion may replace the current owner-provided map.
pub fn effective_permission(
    tool: &str,
    fallback: Permission,
    overrides: &BTreeMap<String, Permission>,
) -> Permission {
    overrides.get(tool).copied().unwrap_or(fallback)
}

/// Stateless decision inputs, provided from current owner policy rather than
/// trusting a stale tool catalog or the frontend's preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolAccess {
    pub module_enabled: bool,
    pub tool_enabled: bool,
    pub dependencies_satisfied: bool,
    pub permission: Permission,
}

impl ToolAccess {
    /// A module switch alone controls discovery, including denied writes.
    pub fn discoverable(self) -> bool {
        self.module_enabled
    }

    /// Check this for every invocation, also when a tool name was cached.
    /// Ask is a request for the owner's selected consent mechanism, not Allow.
    pub fn admission(self) -> Permission {
        if self.module_enabled && self.tool_enabled && self.dependencies_satisfied {
            self.permission
        } else {
            Permission::Deny
        }
    }

    pub fn executes_directly(self) -> bool {
        self.admission() == Permission::Allow
    }

    pub fn requires_approval(self) -> bool {
        self.admission() == Permission::Ask
    }
}

#[cfg(test)]
mod tests {
    use super::{Permission, ToolAccess};

    #[test]
    fn enabled_module_discovers_denied_and_ask_tools_without_executing_them() {
        for permission in [Permission::Deny, Permission::Ask, Permission::Allow] {
            let rule = ToolAccess {
                module_enabled: true,
                tool_enabled: true,
                dependencies_satisfied: true,
                permission,
            };
            assert!(rule.discoverable());
            assert_eq!(rule.admission(), permission);
            assert_eq!(rule.executes_directly(), permission == Permission::Allow);
            assert_eq!(rule.requires_approval(), permission == Permission::Ask);
        }
    }

    #[test]
    fn exact_tool_override_takes_priority_without_affecting_neighbors() {
        let overrides = std::collections::BTreeMap::from([
            ("write-dashboard".to_string(), Permission::Ask),
            ("delete-folder".to_string(), Permission::Deny),
        ]);
        assert_eq!(
            super::effective_permission("write-dashboard", Permission::Deny, &overrides),
            Permission::Ask
        );
        assert_eq!(
            super::effective_permission("delete-folder", Permission::Allow, &overrides),
            Permission::Deny
        );
        assert_eq!(
            super::effective_permission("other-tool", Permission::Allow, &overrides),
            Permission::Allow
        );
    }

    #[test]
    fn module_tool_and_dependency_blocks_override_allow_and_ask() {
        for permission in [Permission::Allow, Permission::Ask] {
            for (module_enabled, tool_enabled, dependencies_satisfied) in [
                (false, true, true),
                (true, false, true),
                (true, true, false),
                (false, false, false),
            ] {
                let rule = ToolAccess {
                    module_enabled,
                    tool_enabled,
                    dependencies_satisfied,
                    permission,
                };
                assert_eq!(rule.discoverable(), module_enabled);
                assert_eq!(rule.admission(), Permission::Deny);
            }
        }
    }

    #[test]
    fn wire_values_are_stable_across_independent_consumers() {
        assert_eq!(
            serde_json::to_string(&Permission::Deny).unwrap(),
            "\"deny\""
        );
        assert_eq!(serde_json::to_string(&Permission::Ask).unwrap(), "\"ask\"");
        assert_eq!(
            serde_json::to_string(&Permission::Allow).unwrap(),
            "\"allow\""
        );
        assert_eq!(
            serde_json::from_str::<Permission>("\"ask\"").unwrap(),
            Permission::Ask
        );
    }
}
