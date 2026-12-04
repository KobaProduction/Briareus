//! Control Panel is the durable authority. Never cache an authorization decision.
use briareus_hand_core::{HandError, JsonHttp};
use reqwest::Method;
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
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    enabled_categories: BTreeSet<String>,
    writes_enabled: bool,
    revision: u64,
}
impl Policy {
    pub(crate) fn enabled(&self, category: &str) -> bool {
        self.enabled_categories.contains(category)
    }
    pub fn allows(&self, tool: &Tool) -> bool {
        let own = categories()
            .get(tool.name.as_ref())
            .is_some_and(|c| self.enabled(c));
        let write = self.writes_enabled
            || tool.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true);
        let deps = match tool.name.as_ref() {
            "grafana_render_grafana_app" => self.enabled("Prometheus") || self.enabled("Loki"),
            "grafana_run_panel_query" => {
                self.enabled("Dashboard") && (self.enabled("Prometheus") || self.enabled("Loki"))
            }
            _ => true,
        };
        own && write && deps
    }
    pub fn allows_call(&self, tool: &Tool, args: Option<&serde_json::Map<String, Value>>) -> bool {
        if !self.allows(tool) {
            return false;
        }
        let arg = |key: &str| args.and_then(|a| a.get(key)).and_then(Value::as_str);
        match tool.name.as_ref() {
            "grafana_render_grafana_app" => match arg("toolName") {
                Some("query_prometheus") => self.enabled("Prometheus"),
                Some("query_loki_logs") => self.enabled("Loki"),
                _ => false,
            },
            // Stored panels can select either datasource without caller knowledge.
            "grafana_run_panel_query" => {
                self.enabled("Dashboard") && (self.enabled("Prometheus") || self.enabled("Loki"))
            }
            "grafana_api_request" => match arg("endpoint") {
                Some(p) if p.starts_with("/api/datasources/") => self.enabled("Datasources"),
                Some(p) if p.starts_with("/api/folders/") => self.enabled("Dashboard"),
                _ => true,
            },
            _ => true,
        }
    }
}
#[derive(Clone)]
pub struct PolicyClient {
    http: JsonHttp,
}
impl PolicyClient {
    pub fn new(url: &str, token: &str) -> Result<Self, HandError> {
        Ok(Self {
            http: JsonHttp::new(url, "Authorization", &format!("Bearer {token}"), true, None)?,
        })
    }
    pub async fn read(&self) -> Result<Policy, HandError> {
        let value = self
            .http
            .json(
                Method::GET,
                &["internal", "runtime-settings", "grafana"],
                &[],
                None,
            )
            .await?;
        let p: Policy = serde_json::from_value(value).map_err(|_| HandError::InvalidResponse)?;
        if p.revision == 0
            || p.enabled_categories
                .iter()
                .any(|c| !categories().values().any(|v| v == c))
        {
            return Err(HandError::InvalidResponse);
        }
        Ok(p)
    }
}
pub fn validate_inventory(tools: &[Tool]) -> Result<(), HandError> {
    let names = tools
        .iter()
        .map(|t| t.name.as_ref())
        .collect::<BTreeSet<_>>();
    if names != categories().keys().map(String::as_str).collect() {
        return Err(HandError::Configuration);
    }
    Ok(())
}
