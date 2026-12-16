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
const MAX_HEALTH_CHECKS: usize = 10;

impl DatasourceList {
    fn validate(&self) -> Result<(), HandError> {
        if !(1..=100).contains(&self.limit) || self.name.len() > 256 || self.kind.len() > 128 {
            return Err(invalid("invalid datasource filter or limit"));
        }
        Ok(())
    }
}

impl DatasourceHealth {
    fn validate(&self) -> Result<(), HandError> {
        if self.uids.len() > 100 || self.kind.len() > 128 {
            return Err(invalid("invalid datasource health filter"));
        }
        for id in &self.uids {
            uid(id)?;
        }
        Ok(())
    }

    fn select(&self, rows: &[Value]) -> Vec<Value> {
        if self.uids.is_empty() {
            return filter(rows, &self.kind, "");
        }
        rows.iter()
            .filter(|row| {
                row["uid"]
                    .as_str()
                    .is_some_and(|id| self.uids.iter().any(|uid| uid == id))
            })
            .cloned()
            .collect()
    }
}

fn datasource_listing(rows: Vec<Value>, offset: usize, limit: usize) -> Result<Value, HandError> {
    let total = rows.len();
    let data = rows
        .iter()
        .skip(offset)
        .take(limit)
        .map(metadata)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "datasources":data, "total":total,
        "hasMore":offset.saturating_add(data.len()) < total,
    }))
}

enum HealthObservation {
    Status(String),
    Unsupported,
    Failed,
}

async fn health_check(
    client: &briareus_hand_core::JsonHttp,
    item: &Value,
) -> Result<HealthObservation, HandError> {
    let id = item["uid"].as_str().ok_or(HandError::InvalidResponse)?;
    uid(id)?;
    let path = ["api", "datasources", "uid", id, "health"];
    Ok(match client.json(Method::GET, &path, &[], None).await {
        Ok(response) => {
            HealthObservation::Status(response["status"].as_str().unwrap_or("UNKNOWN").to_owned())
        }
        Err(HandError::UpstreamStatus(404 | 405 | 501)) => HealthObservation::Unsupported,
        Err(_) => HealthObservation::Failed,
    })
}

#[derive(Default)]
struct HealthReport {
    results: Vec<Value>,
    healthy: usize,
    unhealthy: usize,
    unknown: usize,
}

impl HealthReport {
    fn record(&mut self, item: &Value, observation: HealthObservation) {
        let mut result = json!({
            "uid":item["uid"], "name":item["name"], "type":item["type"],
        });
        match observation {
            HealthObservation::Status(status) => {
                self.count(&status);
                result["status"] = json!(status);
            }
            HealthObservation::Unsupported => {
                self.unknown += 1;
                result["status"] = json!("UNKNOWN");
            }
            HealthObservation::Failed => {
                self.unhealthy += 1;
                result["error"] = json!("health request failed");
            }
        }
        self.results.push(result);
    }

    fn count(&mut self, status: &str) {
        match status {
            "OK" => self.healthy += 1,
            "ERROR" => self.unhealthy += 1,
            _ => self.unknown += 1,
        }
    }

    fn summary(&self, total: usize, offset: usize) -> Value {
        json!({
            "results":self.results, "total":total, "checked":self.results.len(),
            "healthy":self.healthy, "unhealthy":self.unhealthy, "unknown":self.unknown,
            "hasMore":offset.saturating_add(self.results.len()) < total,
        })
    }
}

impl DatasourceGet {
    fn name(&self) -> Result<&str, HandError> {
        self.name
            .as_deref()
            .filter(|value| !value.is_empty() && value.len() <= 256)
            .ok_or_else(|| invalid("provide uid or name"))
    }
}

fn selected_datasource<'a>(rows: &'a [Value], name: &str) -> Result<&'a Value, HandError> {
    rows.iter()
        .find(|row| row["name"].as_str() == Some(name) || row["uid"].as_str() == Some(name))
        .ok_or_else(|| invalid("datasource not found"))
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn datasources(&self, input: &DatasourceList) -> Result<Value, HandError> {
        input.validate()?;
        let response = self.get(&input.account_id, &["api", "datasources"]).await?;
        let rows = filter(
            response.as_array().ok_or(HandError::InvalidResponse)?,
            &input.kind,
            &input.name,
        );
        datasource_listing(rows, input.offset, input.limit)
    }
    pub async fn datasource(&self, input: &DatasourceGet) -> Result<Value, HandError> {
        if let Some(id) = &input.uid {
            uid(id)?;
            let route = ["api", "datasources", "uid", id.as_str()];
            return metadata(&self.get(&input.account_id, &route).await?);
        }
        let name = input.name()?;
        let response = self.get(&input.account_id, &["api", "datasources"]).await?;
        let rows = response.as_array().ok_or(HandError::InvalidResponse)?;
        metadata(selected_datasource(rows, name)?)
    }
    pub async fn datasources_health(&self, input: &DatasourceHealth) -> Result<Value, HandError> {
        input.validate()?;
        let client = self.client(&input.account_id).await?;
        let response = client
            .json(Method::GET, &["api", "datasources"], &[], None)
            .await?;
        let rows = response.as_array().ok_or(HandError::InvalidResponse)?;
        let candidates = input.select(rows);
        let mut report = HealthReport::default();
        // Sequential, capped; no unbounded provider fan-out or diagnostic body exposure.
        for item in candidates.iter().skip(input.offset).take(MAX_HEALTH_CHECKS) {
            report.record(item, health_check(&client, item).await?);
        }
        Ok(report.summary(candidates.len(), input.offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_health_targets_do_not_fall_back_to_category_filtering() {
        let input: DatasourceHealth = serde_json::from_value(json!({
            "account_id":"account", "type":"prometheus", "uids":["tempo-1"],
        }))
        .unwrap();
        let data = vec![json!({"uid":"tempo-1","type":"tempo"})];
        assert_eq!(input.select(&data), data);
    }

    #[test]
    fn unsupported_health_is_unknown_and_transport_failure_is_unhealthy() {
        let mut report = HealthReport::default();
        let source = json!({"uid":"a","name":"read-only","type":"prometheus"});
        report.record(&source, HealthObservation::Unsupported);
        report.record(&source, HealthObservation::Failed);
        report.record(&source, HealthObservation::Status("OK".into()));
        let result = report.summary(3, 0);
        assert_eq!(result["unknown"], 1);
        assert_eq!(result["unhealthy"], 1);
        assert_eq!(result["healthy"], 1);
        assert_eq!(result["results"][0]["status"], "UNKNOWN");
        assert_eq!(result["results"][1]["error"], "health request failed");
    }

    #[test]
    fn datasource_listing_paginates_without_leaking_sensitive_metadata() {
        let data = vec![json!({"uid":"a","name":"db-a","type":"prometheus"})];
        let result = datasource_listing(data, 0, 1).unwrap();
        assert_eq!(result["total"], 1);
        assert_eq!(result["hasMore"], false);
        assert!(result["datasources"][0].get("secureJsonData").is_none());
    }
}
