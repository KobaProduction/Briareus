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
fn ranked(data: &Value, q: &str) -> Result<Value, HandError> {
    let mut matched: Vec<_> = data["items"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .filter(|v| matches(v, q))
        .collect();
    matched.sort_by(|a, b| {
        priority(a["signatureType"].as_str().unwrap_or(""))
            .cmp(&priority(b["signatureType"].as_str().unwrap_or("")))
            .then_with(|| {
                b["popularity"]
                    .as_f64()
                    .unwrap_or(0.0)
                    .total_cmp(&a["popularity"].as_f64().unwrap_or(0.0))
            })
    });
    let total = matched.len();
    let results:Vec<_>=matched.into_iter().take(10).map(|p|{
        let mut warnings=Vec::new();
        if p["status"]=="enterprise"{warnings.push("Requires Grafana Enterprise license");}
        if p["signatureType"]=="private"{warnings.push("Private plugin");}
        if p["angularDetected"]==true{warnings.push("Uses Angular");}
        json!({"pluginId":p["slug"],"name":p["name"],"description":p["description"],"orgName":p["orgName"],"type":p["typeCode"],"version":p["version"],"signatureType":p["signatureType"],"warnings":warnings})
    }).collect();
    Ok(json!({"results":results,"total":total,"truncated":total>10}))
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
    pub async fn install_plugin(&self, p: &PluginInstall) -> Result<Value, HandError> {
        uid(&p.plugin_id)?;
        if let Some(version) = p.version.as_deref() {
            self.authorize_write(p.confirm)?;
            if version.is_empty()
                || version.len() > 128
                || !version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
            {
                return Err(invalid("explicit plugin version required"));
            }
            let _ = self
                .client(&p.account_id)
                .await?
                .json(
                    Method::POST,
                    &["api", "plugins", &p.plugin_id, "install"],
                    &[],
                    Some(&json!({"version":version})),
                )
                .await?;
            Ok(
                json!({"pluginId":p.plugin_id,"version":version,"message":"Grafana accepted the installation request; verify plugin activation with get_plugin."}),
            )
        } else {
            self.connection(&p.account_id).await?;
            let data = catalog()?
                .json(Method::GET, &["api", "plugins", &p.plugin_id], &[], None)
                .await?;
            let version = data["version"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(HandError::InvalidResponse)?;
            Ok(json!({"pluginId":p.plugin_id,"latestVersion":version,"confirmationRequired":true}))
        }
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
}
