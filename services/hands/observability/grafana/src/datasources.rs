//! Adaptation of upstream tools/datasources.go: filtering, pagination and health.
use crate::grafana::{GrafanaApi, invalid, metadata, uid};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize, JsonSchema)]
pub struct DatasourceList {
    pub account_id: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "fifty")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}
#[derive(Deserialize, JsonSchema)]
pub struct DatasourceGet {
    pub account_id: String,
    pub uid: Option<String>,
    pub name: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
pub struct DatasourceHealth {
    pub account_id: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub uids: Vec<String>,
    #[serde(default)]
    pub offset: usize,
}
fn fifty() -> usize {
    50
}
fn filter(rows: &[Value], kind: &str, name: &str) -> Vec<Value> {
    let needle = name.to_lowercase();
    rows.iter()
        .filter(|v| {
            (kind.is_empty() || v["type"].as_str() == Some(kind))
                && (needle.is_empty()
                    || v["name"]
                        .as_str()
                        .is_some_and(|s| s.to_lowercase().contains(&needle)))
        })
        .cloned()
        .collect()
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn datasources(&self, p: &DatasourceList) -> Result<Value, HandError> {
        if !(1..=100).contains(&p.limit) || p.name.len() > 256 || p.kind.len() > 128 {
            return Err(invalid("invalid datasource filter or limit"));
        }
        let data = self.get(&p.account_id, &["api", "datasources"]).await?;
        let rows = filter(
            data.as_array().ok_or(HandError::InvalidResponse)?,
            &p.kind,
            &p.name,
        );
        let total = rows.len();
        let data = rows
            .iter()
            .skip(p.offset)
            .take(p.limit)
            .map(metadata)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(
            json!({"datasources":data,"total":total,"hasMore":p.offset.saturating_add(data.len())<total}),
        )
    }
    pub async fn datasource(&self, p: &DatasourceGet) -> Result<Value, HandError> {
        if let Some(id) = &p.uid {
            uid(id)?;
            return metadata(
                &self
                    .get(&p.account_id, &["api", "datasources", "uid", id])
                    .await?,
            );
        }
        let name = p
            .name
            .as_deref()
            .filter(|v| !v.is_empty() && v.len() <= 256)
            .ok_or_else(|| invalid("provide uid or name"))?;
        let data = self.get(&p.account_id, &["api", "datasources"]).await?;
        let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
        let item = rows
            .iter()
            .find(|r| r["name"].as_str() == Some(name) || r["uid"].as_str() == Some(name))
            .ok_or_else(|| invalid("datasource not found"))?;
        metadata(item)
    }
    pub async fn datasources_health(&self, p: &DatasourceHealth) -> Result<Value, HandError> {
        if p.uids.len() > 100 || p.kind.len() > 128 {
            return Err(invalid("invalid datasource health filter"));
        }
        for id in &p.uids {
            uid(id)?;
        }
        let client = self.client(&p.account_id).await?;
        let data = client
            .json(Method::GET, &["api", "datasources"], &[], None)
            .await?;
        let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
        let list = if p.uids.is_empty() {
            filter(rows, &p.kind, "")
        } else {
            rows.iter()
                .filter(|v| {
                    v["uid"]
                        .as_str()
                        .is_some_and(|id| p.uids.iter().any(|u| u == id))
                })
                .cloned()
                .collect()
        };
        let mut results = Vec::new();
        let (mut healthy, mut unhealthy, mut unknown) = (0, 0, 0);
        // Sequential and capped at ten: no unbounded fan-out. A failed
        // unsupported health endpoint must not be reported as a failed datasource.
        for item in list.iter().skip(p.offset).take(10) {
            let id = item["uid"].as_str().ok_or(HandError::InvalidResponse)?;
            uid(id)?;
            let mut result = json!({"uid":id,"name":item["name"],"type":item["type"]});
            match client
                .json(
                    Method::GET,
                    &["api", "datasources", "uid", id, "health"],
                    &[],
                    None,
                )
                .await
            {
                Ok(v) => {
                    let status = v["status"].as_str().unwrap_or("UNKNOWN");
                    match status {
                        "OK" => healthy += 1,
                        "ERROR" => unhealthy += 1,
                        _ => unknown += 1,
                    }
                    result["status"] = json!(status);
                    // Do not expose provider diagnostic bodies that may include DS secrets.
                }
                Err(HandError::UpstreamStatus(404 | 405 | 501)) => {
                    unknown += 1;
                    result["status"] = json!("UNKNOWN");
                }
                Err(_) => {
                    unhealthy += 1;
                    result["error"] = json!("health request failed");
                }
            }
            results.push(result);
        }
        Ok(
            json!({"results":results,"total":list.len(),"checked":results.len(),"healthy":healthy,"unhealthy":unhealthy,"unknown":unknown,"hasMore":p.offset.saturating_add(results.len())<list.len()}),
        )
    }
}
