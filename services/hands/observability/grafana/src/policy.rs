//! Native catalog validation and parameter-dependent admission.
use briareus_hand_core::HandError;
use rmcp::model::Tool;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

#[derive(Deserialize)]
struct Inventory {
    tools: Vec<Entry>,
    briareus_only: Vec<String>,
}
#[derive(Deserialize)]
struct Entry {
    category: String,
    briareus_tool: Option<String>,
}
static CATEGORIES: OnceLock<BTreeMap<String, String>> = OnceLock::new();
fn categories() -> &'static BTreeMap<String, String> {
    CATEGORIES.get_or_init(|| {
        let inventory: Inventory = serde_json::from_str(include_str!("../upstream-tools.json"))
            .expect("checked upstream inventory");
        let mut result = inventory
            .tools
            .into_iter()
            .filter_map(|x| {
                x.briareus_tool
                    .map(|name| (name, x.category.trim_end_matches('*').to_string()))
            })
            .collect::<BTreeMap<_, _>>();
        for name in inventory.briareus_only {
            let category = match name.as_str() {
                "grafana_sources" | "grafana_connection" => "Connection",
                "grafana_list_alert_rules" => "Alerting",
                _ => panic!("unclassified Briareus tool"),
            };
            result.insert(name, category.into());
        }
        result
    })
}
pub use briareus_grafana_policy::Policy;
use briareus_grafana_policy::{catalog, rule};

pub fn allows_call(
    policy: &Policy,
    tool: &Tool,
    args: Option<&serde_json::Map<String, Value>>,
) -> bool {
    if !policy.allows_name(tool.name.as_ref()) {
        return false;
    }
    let arg = |key: &str| args.and_then(|a| a.get(key)).and_then(Value::as_str);
    match tool.name.as_ref() {
        "grafana_render_grafana_app" => match arg("toolName") {
            Some("query_prometheus") => policy.allows_name("grafana_query_prometheus"),
            Some("query_loki_logs") => policy.allows_name("grafana_query_loki_logs"),
            _ => false,
        },
        "grafana_api_request" => match arg("endpoint") {
            Some(p) if p.starts_with("/api/datasources/") => {
                policy.allows_name("grafana_get_datasource")
            }
            Some(p) if p.starts_with("/api/folders/") => {
                policy.enabled("Dashboard") && policy.allows_name("grafana_search_folders")
            }
            _ => true,
        },
        _ => true,
    }
}
pub fn validate_inventory(tools: &[Tool]) -> Result<(), HandError> {
    let names = tools
        .iter()
        .map(|t| t.name.as_ref())
        .collect::<BTreeSet<_>>();
    if tools.len() != catalog().len()
        || names != categories().keys().map(String::as_str).collect()
        || tools.iter().any(|t| {
            let name = t.name.as_ref();
            rule(name).is_none_or(|r| {
                categories().get(name) != Some(&r.category)
                    || r.read_only
                        != (t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true))
            })
        })
    {
        return Err(HandError::Configuration);
    }
    Ok(())
}
