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

/// The current Policy decoder never accepts this older representation.
/// Validation and migration happen atomically under the owner schema lock.
pub(super) fn convert(revision: i32, json: &str) -> Option<Policy> {
    let v: PersistedV1 = serde_json::from_str(json).ok()?;
    if v.revision != revision || (v.writes_enabled && v.ask_for_write_permission) {
        return None;
    }
    Policy {
        enabled_categories: v.enabled_categories,
        default_write_permission: if v.writes_enabled {
            WritePermission::Allow
        } else if v.ask_for_write_permission {
            WritePermission::Ask
        } else {
            WritePermission::Deny
        },
        inline_approval_enabled: v.inline_approval_enabled,
        inline_approval_minutes: v.inline_approval_minutes,
        write_permissions: v.write_permissions,
        revision: v.revision,
        disabled_tools: v.disabled_tools,
    }
    .normalized()
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forward_conversion_preserves_permissions_without_accepting_unknown_state() {
        let v1 = serde_json::json!({
            "enabled_categories":["Dashboard","Prometheus"],
            "writes_enabled":false,
            "ask_for_write_permission":true,
            "inline_approval_enabled":true,
            "inline_approval_minutes":30,
            "write_permissions":{"grafana_create_folder":"allow","grafana_update_dashboard":"deny"},
            "disabled_tools":["grafana_query_prometheus"],
            "revision":7
        });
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
        assert!(convert(6, &v1.to_string()).is_none());
        let mut unknown = v1.clone();
        unknown["unexpected"] = serde_json::json!(true);
        assert!(convert(7, &unknown.to_string()).is_none());
        let mut conflict = v1;
        conflict["writes_enabled"] = serde_json::json!(true);
        assert!(convert(7, &conflict.to_string()).is_none());
        assert_eq!(
            convert(
                9,
                &serde_json::json!({
                    "enabled_categories":["Dashboard"],"writes_enabled":true,"revision":9
                })
                .to_string()
            )
            .unwrap()
            .default_write_permission,
            WritePermission::Allow
        );
    }
}
