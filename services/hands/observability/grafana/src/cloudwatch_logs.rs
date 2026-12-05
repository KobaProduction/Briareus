//! CloudWatch Logs Insights StartQuery / polling / bounded best-effort cleanup.
use crate::{
    cloud::{query, range},
    cloud_extra::rows,
    grafana::{GrafanaApi, invalid, uid},
};
use briareus_hand_core::{AccountDirectory, HandError, http::JsonHttp};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloudWatchLogs {
    #[serde(rename = "account_id")]
    pub account_id: String,
    datasource_uid: String,
    region: String,
    log_groups: Vec<String>,
    query_string: String,
    start: Option<String>,
    end: Option<String>,
    limit: Option<u32>,
}
fn selection(groups: &[String]) -> Result<(&'static str, Value), HandError> {
    if groups.is_empty()
        || groups.len() > 50
        || groups
            .iter()
            .any(|g| g.trim().is_empty() || g.len() > 1024 || g.chars().any(char::is_control))
    {
        return Err(invalid("1..50 valid log groups required"));
    }
    let n = groups.iter().filter(|g| g.starts_with("arn:")).count();
    match n {
        0 => Ok(("logGroupNames", json!(groups))),
        n if n == groups.len() => {
            let mut list = Vec::new();
            for g in groups {
                let arn = g.strip_suffix(":*").unwrap_or(g);
                let name = arn
                    .split_once(":log-group:")
                    .map(|(_, n)| n)
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| invalid("invalid log group ARN"))?;
                list.push(json!({"arn":arn,"name":name}));
            }
            Ok(("logGroups", json!(list)))
        }
        _ => Err(invalid("log groups must be all names or all ARNs")),
    }
}
fn frames(v: &Value) -> Result<&Vec<Value>, HandError> {
    v["results"]["A"]["frames"]
        .as_array()
        .ok_or(HandError::InvalidResponse)
}
fn query_id(v: &Value) -> Result<String, HandError> {
    for f in frames(v)? {
        if let Some(fields) = f["schema"]["fields"].as_array() {
            for (i, field) in fields.iter().enumerate() {
                if field["name"] == "queryId" {
                    return f["data"]["values"][i][0]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 256)
                        .map(str::to_owned)
                        .ok_or(HandError::InvalidResponse);
                }
            }
        }
    }
    Err(HandError::InvalidResponse)
}
fn status(v: &Value) -> Result<&str, HandError> {
    Ok(frames(v)?
        .iter()
        .find_map(|f| f["schema"]["meta"]["custom"]["Status"].as_str())
        .unwrap_or(""))
}
fn completed(v: &Value, n: u32) -> Result<Value, HandError> {
    let out = rows(v, n)?;
    let records = frames(v)?
        .iter()
        .map(|f| {
            f["schema"]["meta"]["stats"]
                .as_array()
                .and_then(|a| a.iter().find(|x| x["displayName"] == "Records matched"))
                .and_then(|x| x["value"].as_f64())
                .unwrap_or(0.0)
                .max(0.0) as u64
        })
        .sum::<u64>();
    let total = frames(v)?
        .iter()
        .map(|f| f["data"]["values"][0].as_array().map_or(0, Vec::len) as u64)
        .sum::<u64>();
    let logs: Vec<_> =
        out["rows"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?
            .iter()
            .map(|row| {
                row.as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(k, _)| *k != "@ptr" && !k.ends_with("__grafana_internal__"))
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            json!(v.as_str().map(str::to_owned).unwrap_or_else(
                                || if v.is_null() {
                                    String::new()
                                } else {
                                    v.to_string()
                                }
                            )),
                        )
                    })
                    .collect::<serde_json::Map<String, Value>>()
            })
            .collect();
    Ok(
        json!({"logs":logs,"totalFound":records.max(total),"status":"Complete","truncated":total>logs.len() as u64}),
    )
}
struct Cleanup {
    c: Arc<JsonHttp>,
    ds: String,
    time: (i64, i64),
    model: Value,
    finished: bool,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let (c, ds, time, mut model) = (
            self.c.clone(),
            self.ds.clone(),
            self.time,
            self.model.clone(),
        );
        model["subtype"] = json!("StopQuery");
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    query(&c, &ds, "cloudwatch", time, model),
                )
                .await;
            });
        }
    }
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn cloudwatch_logs(&self, p: &CloudWatchLogs) -> Result<Value, HandError> {
        uid(&p.datasource_uid)?;
        let n = p.limit.unwrap_or(100);
        if !(1..=1000).contains(&n)
            || p.region.is_empty()
            || p.region.len() > 64
            || !p
                .region
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || p.query_string.trim().is_empty()
            || p.query_string.len() > 8192
        {
            return Err(invalid("region, query, limit 1..1000 required"));
        }
        let time = range(p.start.as_deref(), p.end.as_deref())?;
        let (key, groups) = selection(&p.log_groups)?;
        let c = self.uncached_client(&p.account_id).await?;
        let meta = c
            .json(
                Method::GET,
                &["api", "datasources", "uid", &p.datasource_uid],
                &[],
                None,
            )
            .await?;
        if meta["type"] != "cloudwatch" {
            return Err(invalid("datasource type does not match tool"));
        }
        let mut model = json!({"type":"logAction","subtype":"StartQuery","queryMode":"Logs","region":p.region,"queryString":p.query_string,"limit":n,"id":"","intervalMs":1,"maxDataPoints":1});
        model[key] = groups;
        let v = tokio::time::timeout(
            Duration::from_secs(10),
            query(&c, &p.datasource_uid, "cloudwatch", time, model),
        )
        .await
        .map_err(|_| HandError::Transport)??;
        let id = query_id(&v)?;
        let model = json!({"type":"logAction","subtype":"GetQueryResults","queryMode":"Logs","region":p.region,"queryId":id,"id":"","intervalMs":1});
        let mut cleanup = Cleanup {
            c: c.clone(),
            ds: p.datasource_uid.clone(),
            time,
            model: model.clone(),
            finished: false,
        };
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut delay = 200;
            loop {
                let v = query(&c, &p.datasource_uid, "cloudwatch", time, model.clone()).await?;
                match status(&v)? {
                    "Complete" => {
                        cleanup.finished = true;
                        return completed(&v, n);
                    }
                    "Running" | "Scheduled" | "" => {}
                    _ => {
                        cleanup.finished = true;
                        return Err(invalid("CloudWatch Logs query finished unsuccessfully"));
                    }
                }
                tokio::time::sleep(Duration::from_millis(delay)).await;
                delay = (delay * 2).min(2000);
            }
        })
        .await
        .map_err(|_| HandError::Transport)?
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_and_frames() {
        assert_eq!(selection(&["/aws/test".into()]).unwrap().0, "logGroupNames");
        assert!(
            selection(&[
                "arn:aws:logs:us-east-1:123:log-group:g".into(),
                "/aws/test".into()
            ])
            .is_err()
        );
        let v = json!({"results":{"A":{"frames":[{"schema":{"fields":[{"name":"queryId"}]},"data":{"values":[["q"]]} }]}}});
        assert_eq!(query_id(&v).unwrap(), "q");
    }
}
