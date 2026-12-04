//! Safe nonmutating dashboard/panel/Explore links, adapted from upstream navigation.go.
use crate::grafana::{GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Url;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Deeplink {
    #[serde(rename = "account_id")]
    pub account_id: String,
    pub resource_type: String,
    pub dashboard_uid: Option<String>,
    pub datasource_uid: Option<String>,
    pub panel_id: Option<u64>,
    #[serde(default)]
    pub queries: Vec<Value>,
    #[serde(default)]
    pub query_params: BTreeMap<String, String>,
    pub time_range: Option<TimeRange>,
    #[serde(default)]
    pub shorten: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct TimeRange {
    from: String,
    to: String,
}
fn time_param(value: &str) -> Result<String, HandError> {
    if value.is_empty() || value.len() > 128 {
        return Err(invalid("invalid time range parameter"));
    }
    if value.starts_with("now") || value.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(value.into());
    }
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|v| {
            v.with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        })
        .map_err(|_| invalid("invalid time range parameter"))
}
fn link(base: &str, p: &Deeplink) -> Result<String, HandError> {
    if p.shorten {
        return Err(invalid(
            "URL shortening requires a future mutating operation; use a full link",
        ));
    }
    let mut url = Url::parse(base).map_err(|_| HandError::Configuration)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(HandError::Configuration);
    }
    let mut params = p.query_params.clone();
    if params.len() > 50 || params.iter().any(|(k, v)| k.len() > 128 || v.len() > 4096) {
        return Err(invalid("query params exceed bounds"));
    }
    let time = p
        .time_range
        .as_ref()
        .map(|r| Ok::<_, HandError>(json!({"from":time_param(&r.from)?,"to":time_param(&r.to)?})))
        .transpose()?;
    match p.resource_type.as_str() {
        "dashboard" | "panel" => {
            let id = p
                .dashboard_uid
                .as_deref()
                .ok_or_else(|| invalid("dashboardUid is required"))?;
            uid(id)?;
            url.path_segments_mut()
                .map_err(|_| HandError::Configuration)?
                .pop_if_empty()
                .extend(["d", id]);
            if p.resource_type == "panel" {
                let id = p
                    .panel_id
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("panelId must be positive"))?;
                params.insert("viewPanel".into(), id.to_string());
            }
            if let Some(t) = time {
                params.insert("from".into(), t["from"].as_str().unwrap_or("").into());
                params.insert("to".into(), t["to"].as_str().unwrap_or("").into());
            }
        }
        "explore" => {
            let id = p
                .datasource_uid
                .as_deref()
                .ok_or_else(|| invalid("datasourceUid is required"))?;
            uid(id)?;
            url.path_segments_mut()
                .map_err(|_| HandError::Configuration)?
                .pop_if_empty()
                .push("explore");
            if p.queries.len() > 20
                || p.queries
                    .iter()
                    .any(|q| !q.is_object() || q.to_string().len() > 16384)
            {
                return Err(invalid("query objects exceed bounds"));
            }
            let mut queries = p.queries.clone();
            for q in &mut queries {
                if q.get("datasource")
                    .is_none_or(|v| v.is_null() || v.as_str() == Some(""))
                {
                    q["datasource"] = json!({"uid":id});
                }
            }
            let mut pane = json!({"datasource":id,"queries":queries});
            if let Some(t) = time {
                pane["range"] = t;
            }
            params.insert("schemaVersion".into(), "1".into());
            params.insert("panes".into(), json!({"a":pane}).to_string());
        }
        _ => return Err(invalid("resourceType must be dashboard, panel or explore")),
    }
    url.query_pairs_mut().extend_pairs(params);
    Ok(url.to_string())
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn deeplink(&self, p: &Deeplink) -> Result<Value, HandError> {
        let account = self.connection(&p.account_id).await?;
        let base = account["base_url"]
            .as_str()
            .ok_or(HandError::InvalidResponse)?;
        Ok(json!(link(base, p)?))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panel_link_keeps_subpath() {
        let p:Deeplink=serde_json::from_value(json!({"account_id":"a","resourceType":"panel","dashboardUid":"cpu","panelId":5,"timeRange":{"from":"now-1h","to":"now"}})).unwrap();
        let result = link("https://grafana.example.test/ops/", &p).unwrap();
        assert!(result.starts_with("https://grafana.example.test/ops/d/cpu?"));
        assert!(result.contains("viewPanel=5"));
        assert!(link("https://a:b@grafana.example.test", &p).is_err());
    }
}
