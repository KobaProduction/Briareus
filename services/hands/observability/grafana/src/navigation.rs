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

fn validated_base_url(base: &str) -> Result<Url, HandError> {
    let url = Url::parse(base).map_err(|_| HandError::Configuration)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(HandError::Configuration);
    }
    Ok(url)
}

fn validated_query_params(input: &Deeplink) -> Result<BTreeMap<String, String>, HandError> {
    let params = input.query_params.clone();
    if params.len() > 50
        || params
            .iter()
            .any(|(key, value)| key.len() > 128 || value.len() > 4096)
    {
        return Err(invalid("query params exceed bounds"));
    }
    Ok(params)
}

fn deeplink_time(input: &Deeplink) -> Result<Option<Value>, HandError> {
    input
        .time_range
        .as_ref()
        .map(|range| Ok(json!({"from":time_param(&range.from)?,"to":time_param(&range.to)?})))
        .transpose()
}

fn panel_query(input: &Deeplink, params: &mut BTreeMap<String, String>) -> Result<(), HandError> {
    if input.resource_type == "panel" {
        let panel = input
            .panel_id
            .filter(|id| *id > 0)
            .ok_or_else(|| invalid("panelId must be positive"))?;
        params.insert("viewPanel".into(), panel.to_string());
    }
    Ok(())
}

fn dashboard_time(params: &mut BTreeMap<String, String>, time: Option<&Value>) {
    if let Some(time) = time {
        params.insert("from".into(), time["from"].as_str().unwrap_or("").into());
        params.insert("to".into(), time["to"].as_str().unwrap_or("").into());
    }
}

fn dashboard_path(
    url: &mut Url,
    input: &Deeplink,
    params: &mut BTreeMap<String, String>,
    time: Option<&Value>,
) -> Result<(), HandError> {
    let dashboard = input
        .dashboard_uid
        .as_deref()
        .ok_or_else(|| invalid("dashboardUid is required"))?;
    uid(dashboard)?;
    url.path_segments_mut()
        .map_err(|_| HandError::Configuration)?
        .pop_if_empty()
        .extend(["d", dashboard]);
    panel_query(input, params)?;
    dashboard_time(params, time);
    Ok(())
}

fn explore_queries(input: &Deeplink, datasource: &str) -> Result<Vec<Value>, HandError> {
    if input.queries.len() > 20
        || input
            .queries
            .iter()
            .any(|query| !query.is_object() || query.to_string().len() > 16384)
    {
        return Err(invalid("query objects exceed bounds"));
    }
    let mut queries = input.queries.clone();
    for query in &mut queries {
        if query
            .get("datasource")
            .is_none_or(|value| value.is_null() || value.as_str() == Some(""))
        {
            query["datasource"] = json!({"uid":datasource});
        }
    }
    Ok(queries)
}

fn explore_path(
    url: &mut Url,
    input: &Deeplink,
    params: &mut BTreeMap<String, String>,
    time: Option<Value>,
) -> Result<(), HandError> {
    let datasource = input
        .datasource_uid
        .as_deref()
        .ok_or_else(|| invalid("datasourceUid is required"))?;
    uid(datasource)?;
    url.path_segments_mut()
        .map_err(|_| HandError::Configuration)?
        .pop_if_empty()
        .push("explore");
    let queries = explore_queries(input, datasource)?;
    let mut pane = json!({"datasource":datasource,"queries":queries});
    if let Some(time) = time {
        pane["range"] = time;
    }
    params.insert("schemaVersion".into(), "1".into());
    params.insert("panes".into(), json!({"a":pane}).to_string());
    Ok(())
}

fn link(base: &str, input: &Deeplink) -> Result<String, HandError> {
    if input.shorten {
        return Err(invalid(
            "URL shortening requires a future mutating operation; use a full link",
        ));
    }
    let mut url = validated_base_url(base)?;
    let mut params = validated_query_params(input)?;
    let time = deeplink_time(input)?;
    match input.resource_type.as_str() {
        "dashboard" | "panel" => dashboard_path(&mut url, input, &mut params, time.as_ref())?,
        "explore" => explore_path(&mut url, input, &mut params, time)?,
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
    fn explore_link_binds_datasource_and_time_range() {
        let input: Deeplink = serde_json::from_value(json!({
            "account_id":"a",
            "resourceType":"explore",
            "datasourceUid":"loki",
            "queries":[
                {"refId":"A","expr":"{app=\"api\"}"},
                {"refId":"B","datasource":{"uid":"other"},"expr":"{}"}
            ],
            "timeRange":{"from":"now-1h","to":"now"}
        }))
        .unwrap();
        let url = Url::parse(&link("https://grafana.example.test/ops/", &input).unwrap()).unwrap();
        let params: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        let panes: Value = serde_json::from_str(&params["panes"]).unwrap();
        assert_eq!(panes["a"]["datasource"], "loki");
        assert_eq!(panes["a"]["queries"][0]["datasource"]["uid"], "loki");
        assert_eq!(panes["a"]["queries"][1]["datasource"]["uid"], "other");
        assert_eq!(panes["a"]["range"]["from"], "now-1h");
    }

    #[test]
    fn deeplink_rejects_untrusted_bases_and_unbounded_query_params() {
        let input: Deeplink = serde_json::from_value(json!({
            "account_id":"a","resourceType":"dashboard","dashboardUid":"cpu"
        }))
        .unwrap();
        assert!(link("ftp://grafana.example.test", &input).is_err());
        assert!(link("https://user:secret@grafana.example.test", &input).is_err());
        let mut oversized = input;
        oversized.query_params = (0..51)
            .map(|index| (index.to_string(), "v".into()))
            .collect();
        assert!(link("https://grafana.example.test", &oversized).is_err());
    }

    #[test]
    fn panel_link_keeps_subpath() {
        let p:Deeplink=serde_json::from_value(json!({"account_id":"a","resourceType":"panel","dashboardUid":"cpu","panelId":5,"timeRange":{"from":"now-1h","to":"now"}})).unwrap();
        let result = link("https://grafana.example.test/ops/", &p).unwrap();
        assert!(result.starts_with("https://grafana.example.test/ops/d/cpu?"));
        assert!(result.contains("viewPanel=5"));
        assert!(link("https://a:b@grafana.example.test", &p).is_err());
    }
}
