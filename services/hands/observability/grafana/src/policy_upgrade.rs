//! One-time, forward-only conversion of persisted Grafana owner policy v1.
//! This is database migration input, never a supported API or runtime format.
use briareus_grafana_policy::{Policy, WritePermission};
use serde::Deserialize;
use std::collections::BTreeMap;

fn default_minutes() -> u16 {
    60
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedV1 {
    enabled_categories: Vec<String>,
    writes_enabled: bool,
    #[serde(default)]
    ask_for_write_permission: bool,
    #[serde(default)]
    inline_approval_enabled: bool,
    #[serde(default = "default_minutes")]
    inline_approval_minutes: u16,
    #[serde(default)]
    write_permissions: BTreeMap<String, WritePermission>,
    revision: i32,
    #[serde(default)]
    disabled_tools: Vec<String>,
}

impl PersistedV1 {
    fn validate(&self, revision: i32) -> Option<()> {
        if self.revision != revision || (self.writes_enabled && self.ask_for_write_permission) {
            return None;
        }
        Some(())
    }

    fn permission(&self) -> WritePermission {
        match (self.writes_enabled, self.ask_for_write_permission) {
            (true, _) => WritePermission::Allow,
            (false, true) => WritePermission::Ask,
            (false, false) => WritePermission::Deny,
        }
    }

    fn into_policy(self) -> Policy {
        let permission = self.permission();
        Policy {
            enabled_categories: self.enabled_categories,
            default_write_permission: permission,
            inline_approval_enabled: self.inline_approval_enabled,
            inline_approval_minutes: self.inline_approval_minutes,
            write_permissions: self.write_permissions,
            revision: self.revision,
            disabled_tools: self.disabled_tools,
        }
    }
}

/// The current Policy decoder never accepts this older representation.
/// Validation and migration happen atomically under the owner schema lock.
pub(super) fn convert(revision: i32, json: &str) -> Option<Policy> {
    let persisted: PersistedV1 = serde_json::from_str(json).ok()?;
    persisted.validate(revision)?;
    persisted.into_policy().normalized().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn legacy_fixture() -> serde_json::Value {
        serde_json::json!({
            "enabled_categories":["Dashboard","Prometheus"],
            "writes_enabled":false,
            "ask_for_write_permission":true,
            "inline_approval_enabled":true,
            "inline_approval_minutes":30,
            "write_permissions":{
                "grafana_create_folder":"allow","grafana_update_dashboard":"deny",
            },
            "disabled_tools":["grafana_query_prometheus"],
            "revision":7,
        })
    }

    #[test]
    fn forward_conversion_preserves_permissions_without_accepting_unknown_state() {
        let v1 = legacy_fixture();
        let converted = convert(7, &v1.to_string()).unwrap();
        assert_eq!(converted.default_write_permission, WritePermission::Ask);
        assert!(converted.inline_approval_enabled);
        assert_eq!(converted.inline_approval_minutes, 30);
        assert_eq!(
            converted.write_permission("grafana_create_folder"),
            WritePermission::Allow
        );
        assert_eq!(
            converted.write_permission("grafana_update_dashboard"),
            WritePermission::Deny
        );
        assert_eq!(converted.disabled_tools, vec!["grafana_query_prometheus"]);
    }

    #[test]
    fn migration_rejects_stale_revision_unrecognized_fields_and_conflicting_grants() {
        let v1 = legacy_fixture();
        assert!(convert(6, &v1.to_string()).is_none());
        let mut unknown = v1.clone();
        unknown["unexpected"] = serde_json::json!(true);
        assert!(convert(7, &unknown.to_string()).is_none());
        let mut conflict = v1;
        conflict["writes_enabled"] = serde_json::json!(true);
        assert!(convert(7, &conflict.to_string()).is_none());
    }

    #[test]
    fn migration_preserves_explicit_legacy_write_grants() {
        let allow = serde_json::json!({
            "enabled_categories":["Dashboard"],"writes_enabled":true,"revision":9,
        });
        let policy = convert(9, &allow.to_string()).unwrap();
        assert_eq!(policy.default_write_permission, WritePermission::Allow);
    }
}
