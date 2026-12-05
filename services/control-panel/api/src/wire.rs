//! Frozen provider response contracts. Validate without altering the provider's
//! JSON or adding optional default fields. Schemas contain local refs only.
use serde_json::Value;
use std::{collections::BTreeMap, sync::LazyLock};
static CONTRACTS: LazyLock<BTreeMap<String, jsonschema::Validator>> = LazyLock::new(|| {
    let schemas: BTreeMap<String, Value> =
        serde_json::from_str(include_str!("../contracts/provider-wire.json"))
            .expect("checked provider schemas");
    schemas
        .into_iter()
        .map(|(name, schema)| {
            let validator =
                jsonschema::validator_for(&schema).expect("checked local provider schema");
            (name, validator)
        })
        .collect()
});
pub fn valid(name: &str, value: &Value) -> bool {
    CONTRACTS.get(name).is_some_and(|v| v.is_valid(value))
}
pub fn tool_contract(name: &str) -> Option<&'static str> {
    Some(match name {
        "browser_status" | "browser_set_theme" | "browser_set_tab_policy" | "browser_restart" => {
            "BrowserStatus"
        }
        "browser_set_viewport" => "BrowserViewportResult",
        "browser_debug_target" => "BrowserDebugTarget",
        "browser_hard_stop" => "BrowserStopResult",
        "browser_external_status" => "ExternalBrowserStatus",
        "browser_external_connect" | "browser_external_disconnect" | "browser_external_reset" => {
            "ExternalBrowserAction"
        }
        "terminal_status" => "TerminalStatus",
        "workspace_list" => "WorkspaceList",
        "job_list" => "JobList",
        "job_status" | "job_cancel" => "TerminalJob",
        "job_read" => "JobTail",
        "job_delete" => "JobDeletion",
        "job_cleanup" => "JobCleanup",
        "workspace_delete" => "WorkspaceDeletion",
        "project_session_info" => "AnalysisSession",
        _ => return None,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn browser_viewport_revision_is_optional_nonnegative_integer() {
        let mut response = json!({"page_id":"fixture","viewport":{"width":913,"height":517},"requested_viewport":{"width":913,"height":517}});
        assert!(valid("BrowserViewportResult", &response));
        response["viewport_revision"] = json!(1);
        assert!(valid("BrowserViewportResult", &response));
        for invalid in [json!(-1), json!(1.5), json!("1"), json!(null)] {
            response["viewport_revision"] = invalid;
            assert!(!valid("BrowserViewportResult", &response));
        }
        response["viewport_revision"] = json!(0);
        response["unexpected"] = json!(true);
        assert!(!valid("BrowserViewportResult", &response));
    }
    #[test]
    fn known_fields_are_strict_and_optional_fields_stay_optional() {
        assert!(valid(
            "BrowserStatus",
            &json!({"running":true,"pages":[{"page_id":"fixture"}]})
        ));
        assert!(!valid("BrowserStatus", &json!({"running":"true"})));
        assert!(!valid(
            "BrowserStatus",
            &json!({"running":true,"unknown":true})
        ));
        assert!(!valid(
            "BrowserStatus",
            &json!({"running":true,"pages":[{"page_id":1}]})
        ));
        assert!(valid(
            "AnalysisOverview",
            &json!({"workers":[{"worker_index":1,"extension":42}],"projects":[]})
        ));
    }
}
