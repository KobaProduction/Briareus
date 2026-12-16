//! Public Grafana catalog reads are anonymous and isolated from provider credentials.
use crate::grafana::{GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError, http::JsonHttp};
use reqwest::{Method, header::HeaderMap};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginSearch {
    pub account_id: String,
    query: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginInstall {
    #[serde(rename = "account_id")]
    pub account_id: String,
    plugin_id: String,
    version: Option<String>,
    #[serde(default)]
    confirm: bool,
}
fn catalog() -> Result<JsonHttp, HandError> {
    JsonHttp::anonymous("https://grafana.com", true, None, HeaderMap::new())
}
fn priority(s: &str) -> u8 {
    match s {
        "grafana" => 0,
        "commercial" => 1,
        "community" => 2,
        _ => 3,
    }
}
fn matches(v: &Value, q: &str) -> bool {
    ["name", "slug", "description"]
        .iter()
        .any(|k| v[*k].as_str().is_some_and(|s| s.to_lowercase().contains(q)))
        || v["keywords"].as_array().is_some_and(|a| {
            a.iter()
                .any(|s| s.as_str().is_some_and(|s| s.to_lowercase().contains(q)))
        })
}

fn catalog_warnings(plugin: &Value) -> Vec<&'static str> {
    let mut warnings = Vec::new();
    if plugin["status"] == "enterprise" {
        warnings.push("Requires Grafana Enterprise license");
    }
    if plugin["signatureType"] == "private" {
        warnings.push("Private plugin");
    }
    if plugin["angularDetected"] == true {
        warnings.push("Uses Angular");
    }
    warnings
}

fn public_plugin_summary(plugin: &Value) -> Value {
    json!({
        "pluginId":plugin["slug"], "name":plugin["name"],
        "description":plugin["description"], "orgName":plugin["orgName"],
        "type":plugin["typeCode"], "version":plugin["version"],
        "signatureType":plugin["signatureType"], "warnings":catalog_warnings(plugin),
    })
}

fn catalog_order(a: &Value, b: &Value) -> std::cmp::Ordering {
    priority(a["signatureType"].as_str().unwrap_or(""))
        .cmp(&priority(b["signatureType"].as_str().unwrap_or("")))
        .then_with(|| {
            b["popularity"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&a["popularity"].as_f64().unwrap_or(0.0))
        })
}

fn validate_plugin_version(version: &str) -> Result<(), HandError> {
    if version.is_empty()
        || version.len() > 128
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
    {
        return Err(invalid("explicit plugin version required"));
    }
    Ok(())
}

fn ranked(data: &Value, query: &str) -> Result<Value, HandError> {
    let mut matches: Vec<_> = data["items"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .filter(|plugin| matches(plugin, query))
        .collect();
    matches.sort_by(|a, b| catalog_order(a, b));
    let total = matches.len();
    let results: Vec<_> = matches
        .into_iter()
        .take(10)
        .map(public_plugin_summary)
        .collect();
    Ok(json!({"results":results,"total":total,"truncated":total > 10}))
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn search_plugin_information(&self, p: &PluginSearch) -> Result<Value, HandError> {
        let q = p.query.trim().to_lowercase();
        if q.is_empty() || q.len() > 256 {
            return Err(invalid("query required, <=256 characters"));
        }
        self.connection(&p.account_id).await?;
        let data = catalog()?
            .json(Method::GET, &["api", "plugins"], &[], None)
            .await?;
        ranked(&data, &q)
    }

    async fn request_plugin_install(
        &self,
        input: &PluginInstall,
        version: &str,
    ) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        validate_plugin_version(version)?;
        // Installation uses only the selected account's authenticated Grafana client.
        self.client(&input.account_id)
            .await?
            .json(
                Method::POST,
                &["api", "plugins", &input.plugin_id, "install"],
                &[],
                Some(&json!({"version":version})),
            )
            .await?;
        Ok(json!({
            "pluginId":input.plugin_id, "version":version,
            "message":"Grafana accepted the installation request; verify plugin activation with get_plugin.",
        }))
    }

    async fn plugin_version_preview(&self, input: &PluginInstall) -> Result<Value, HandError> {
        self.connection(&input.account_id).await?;
        // Never send provider credentials to the anonymous grafana.com catalog.
        let data = catalog()?
            .json(
                Method::GET,
                &["api", "plugins", &input.plugin_id],
                &[],
                None,
            )
            .await?;
        let version = data["version"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or(HandError::InvalidResponse)?;
        Ok(json!({
            "pluginId":input.plugin_id, "latestVersion":version,
            "confirmationRequired":true,
        }))
    }

    pub async fn install_plugin(&self, input: &PluginInstall) -> Result<Value, HandError> {
        uid(&input.plugin_id)?;
        if let Some(version) = input.version.as_deref() {
            return self.request_plugin_install(input, version).await;
        }
        self.plugin_version_preview(input).await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_order() {
        let v = json!({"items":[{"slug":"loki-b","signatureType":"community","popularity":100},{"slug":"loki-a","signatureType":"grafana","popularity":1},{"slug":"other"}]});
        let r = ranked(&v, "loki").unwrap();
        assert_eq!(r["total"], 2);
        assert_eq!(r["results"][0]["pluginId"], "loki-a");
    }

    #[test]
    fn public_catalog_projection_never_returns_internal_plugin_fields() {
        let plugin = json!({
            "slug":"private-plugin","name":"Private Plugin","status":"enterprise",
            "signatureType":"private","angularDetected":true,
            "privateSettings":{"token":"secret"},
        });
        let result = public_plugin_summary(&plugin);
        assert!(
            result["warnings"]
                .as_array()
                .is_some_and(|warnings| warnings.len() == 3)
        );
        assert!(result.get("privateSettings").is_none());
        assert!(!result.to_string().contains("secret"));
    }

    #[test]
    fn installation_versions_are_bounded_identifiers_not_urls_or_paths() {
        assert!(validate_plugin_version("1.2.3+build-1").is_ok());
        assert!(validate_plugin_version("").is_err());
        assert!(validate_plugin_version("../version").is_err());
        assert!(validate_plugin_version("v1?token=secret").is_err());
        assert!(validate_plugin_version(&"x".repeat(129)).is_err());
    }
}
