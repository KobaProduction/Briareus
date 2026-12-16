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

fn validate_log_groups(groups: &[String]) -> Result<(), HandError> {
    if groups.is_empty()
        || groups.len() > 50
        || groups.iter().any(|group| {
            group.trim().is_empty() || group.len() > 1024 || group.chars().any(char::is_control)
        })
    {
        return Err(invalid("1..50 valid log groups required"));
    }
    Ok(())
}

fn arn_log_group(group: &str) -> Result<Value, HandError> {
    let arn = group.strip_suffix(":*").unwrap_or(group);
    let name = arn
        .split_once(":log-group:")
        .map(|(_, name)| name)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("invalid log group ARN"))?;
    Ok(json!({"arn":arn,"name":name}))
}

fn selection(groups: &[String]) -> Result<(&'static str, Value), HandError> {
    validate_log_groups(groups)?;
    let count = groups
        .iter()
        .filter(|group| group.starts_with("arn:"))
        .count();
    match count {
        0 => Ok(("logGroupNames", json!(groups))),
        count if count == groups.len() => {
            let arns = groups
                .iter()
                .map(|group| arn_log_group(group))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(("logGroups", json!(arns)))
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
    for frame in frames(v)? {
        let index = frame["schema"]["fields"]
            .as_array()
            .and_then(|fields| fields.iter().position(|field| field["name"] == "queryId"));
        if let Some(index) = index {
            return frame["data"]["values"][index][0]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .map(str::to_owned)
                .ok_or(HandError::InvalidResponse);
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

fn matched_records(frames: &[Value]) -> u64 {
    frames
        .iter()
        .map(|frame| {
            frame["schema"]["meta"]["stats"]
                .as_array()
                .and_then(|stats| {
                    stats
                        .iter()
                        .find(|item| item["displayName"] == "Records matched")
                })
                .and_then(|item| item["value"].as_f64())
                .unwrap_or(0.0)
                .max(0.0) as u64
        })
        .sum()
}

fn returned_records(frames: &[Value]) -> u64 {
    frames
        .iter()
        .map(|frame| frame["data"]["values"][0].as_array().map_or(0, Vec::len) as u64)
        .sum()
}

fn safe_log_value(value: &Value) -> Value {
    json!(value.as_str().map(str::to_owned).unwrap_or_else(|| {
        if value.is_null() {
            String::new()
        } else {
            value.to_string()
        }
    }))
}

fn safe_log_row(row: &Value) -> serde_json::Map<String, Value> {
    row.as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| *key != "@ptr" && !key.ends_with("__grafana_internal__"))
        .map(|(key, value)| (key.to_owned(), safe_log_value(value)))
        .collect()
}

fn sanitized_logs(response: &Value, limit: u32) -> Result<Vec<Value>, HandError> {
    let output = rows(response, limit)?;
    let records = output["rows"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    Ok(records
        .iter()
        .map(|row| Value::Object(safe_log_row(row)))
        .collect())
}

fn completed(response: &Value, limit: u32) -> Result<Value, HandError> {
    let frames = frames(response)?;
    let matched = matched_records(frames);
    let returned = returned_records(frames);
    let logs = sanitized_logs(response, limit)?;
    Ok(json!({
        "logs": logs, "totalFound":matched.max(returned),
        "status":"Complete", "truncated":returned > logs.len() as u64,
    }))
}

const START_QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_QUERY_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const INITIAL_POLL_DELAY: u64 = 200;
const MAX_POLL_DELAY: u64 = 2000;

struct CloudWatchRequest<'a> {
    input: &'a CloudWatchLogs,
    limit: u32,
    window: (i64, i64),
    log_groups: (&'static str, Value),
}

fn validate_cloudwatch_input(input: &CloudWatchLogs, limit: u32) -> Result<(), HandError> {
    uid(&input.datasource_uid)?;
    let region = &input.region;
    if !(1..=1000).contains(&limit)
        || region.is_empty()
        || region.len() > 64
        || !region
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || input.query_string.trim().is_empty()
        || input.query_string.len() > 8192
    {
        return Err(invalid("region, query, limit 1..1000 required"));
    }
    Ok(())
}

impl<'a> CloudWatchRequest<'a> {
    fn new(input: &'a CloudWatchLogs) -> Result<Self, HandError> {
        let limit = input.limit.unwrap_or(100);
        validate_cloudwatch_input(input, limit)?;
        let window = range(input.start.as_deref(), input.end.as_deref())?;
        let log_groups = selection(&input.log_groups)?;
        Ok(Self {
            input,
            limit,
            window,
            log_groups,
        })
    }

    fn start_model(&self) -> Value {
        let mut model = json!({
            "type":"logAction", "subtype":"StartQuery", "queryMode":"Logs",
            "region":self.input.region, "queryString":self.input.query_string,
            "limit":self.limit, "id":"", "intervalMs":1, "maxDataPoints":1,
        });
        model[self.log_groups.0] = self.log_groups.1.clone();
        model
    }

    fn polling_model(&self, query_id: &str) -> Value {
        json!({
            "type":"logAction", "subtype":"GetQueryResults", "queryMode":"Logs",
            "region":self.input.region, "queryId":query_id, "id":"", "intervalMs":1,
        })
    }
}

async fn validate_cloudwatch_datasource(
    client: &JsonHttp,
    datasource_uid: &str,
) -> Result<(), HandError> {
    let source = client
        .json(
            Method::GET,
            &["api", "datasources", "uid", datasource_uid],
            &[],
            None,
        )
        .await?;
    if source["type"] != "cloudwatch" {
        return Err(invalid("datasource type does not match tool"));
    }
    Ok(())
}

async fn start_cloudwatch_query(
    client: &JsonHttp,
    request: &CloudWatchRequest<'_>,
) -> Result<String, HandError> {
    let result = tokio::time::timeout(
        START_QUERY_TIMEOUT,
        query(
            client,
            &request.input.datasource_uid,
            "cloudwatch",
            request.window,
            request.start_model(),
        ),
    )
    .await
    .map_err(|_| HandError::Transport)??;
    query_id(&result)
}

struct Cleanup {
    c: Arc<JsonHttp>,
    ds: String,
    time: (i64, i64),
    model: Value,
    finished: bool,
}

struct StopQueryRequest {
    client: Arc<JsonHttp>,
    datasource_uid: String,
    time: (i64, i64),
    model: Value,
}

impl Cleanup {
    fn new(client: Arc<JsonHttp>, request: &CloudWatchRequest<'_>, query_id: &str) -> Self {
        Self {
            c: client,
            ds: request.input.datasource_uid.clone(),
            time: request.window,
            model: request.polling_model(query_id),
            finished: false,
        }
    }

    fn observe(&mut self, response: &Value, limit: u32) -> Result<Option<Value>, HandError> {
        match status(response)? {
            "Complete" => {
                self.finished = true;
                Ok(Some(completed(response, limit)?))
            }
            "Running" | "Scheduled" | "" => Ok(None),
            _ => {
                self.finished = true;
                Err(invalid("CloudWatch Logs query finished unsuccessfully"))
            }
        }
    }

    async fn poll(&mut self, limit: u32) -> Result<Value, HandError> {
        let mut delay = INITIAL_POLL_DELAY;
        loop {
            let response = query(
                &self.c,
                &self.ds,
                "cloudwatch",
                self.time,
                self.model.clone(),
            )
            .await?;
            if let Some(result) = self.observe(&response, limit)? {
                return Ok(result);
            }
            tokio::time::sleep(Duration::from_millis(delay)).await;
            delay = (delay * 2).min(MAX_POLL_DELAY);
        }
    }

    fn stop_query_request(&self) -> Option<StopQueryRequest> {
        if self.finished {
            return None;
        }
        let mut model = self.model.clone();
        model["subtype"] = json!("StopQuery");
        Some(StopQueryRequest {
            client: self.c.clone(),
            datasource_uid: self.ds.clone(),
            time: self.time,
            model,
        })
    }

    fn schedule_stop_query(&self) {
        let Some(request) = self.stop_query_request() else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = tokio::time::timeout(
                    STOP_QUERY_TIMEOUT,
                    query(
                        &request.client,
                        &request.datasource_uid,
                        "cloudwatch",
                        request.time,
                        request.model,
                    ),
                )
                .await;
            });
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.schedule_stop_query();
    }
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn cloudwatch_logs(&self, input: &CloudWatchLogs) -> Result<Value, HandError> {
        let request = CloudWatchRequest::new(input)?;
        let client = self.uncached_client(&input.account_id).await?;
        validate_cloudwatch_datasource(&client, &input.datasource_uid).await?;
        let query_id = start_cloudwatch_query(&client, &request).await?;
        // Drop of a live query initiates bounded best-effort StopQuery after cancellation.
        let mut cleanup = Cleanup::new(client, &request, &query_id);
        tokio::time::timeout(POLL_QUERY_TIMEOUT, cleanup.poll(request.limit))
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

    #[test]
    fn cloudwatch_request_preserves_log_group_modes_and_query_limits() {
        let input: CloudWatchLogs = serde_json::from_value(json!({
            "account_id":"test", "datasourceUid":"cloudwatch-1",
            "region":"us-east-1", "logGroups":["/aws/lambda/example"],
            "queryString":"fields @timestamp | limit 10", "limit": 10,
        }))
        .unwrap();
        let request = CloudWatchRequest::new(&input).unwrap();
        assert_eq!(request.start_model()["subtype"], "StartQuery");
        assert_eq!(
            request.start_model()["logGroupNames"][0],
            "/aws/lambda/example"
        );
        assert_eq!(request.polling_model("query-1")["queryId"], "query-1");
    }

    #[test]
    fn cloudwatch_rejects_mixed_groups_and_sanitizes_internal_fields() {
        assert!(
            selection(&[
                "arn:aws:logs:us-east-1:123:log-group:g".into(),
                "/aws/lambda/example".into(),
            ])
            .is_err()
        );
        let row = json!({
            "message":"ok", "count":2, "empty":null,
            "@ptr":"do-not-return", "aws__grafana_internal__":"do-not-return",
        });
        let safe = safe_log_row(&row);
        assert_eq!(safe["message"], "ok");
        assert_eq!(safe["count"], "2");
        assert_eq!(safe["empty"], "");
        assert!(!safe.contains_key("@ptr"));
        assert!(!safe.contains_key("aws__grafana_internal__"));
    }

    #[test]
    fn cloudwatch_arn_suffix_is_stripped_without_altering_name() {
        let (key, value) =
            selection(&["arn:aws:logs:us-east-1:123:log-group:app:*".into()]).unwrap();
        assert_eq!(key, "logGroups");
        assert_eq!(value[0]["name"], "app");
        assert_eq!(value[0]["arn"], "arn:aws:logs:us-east-1:123:log-group:app");
    }

    fn cleanup_test_input() -> CloudWatchLogs {
        serde_json::from_value(json!({
            "account_id":"test", "datasourceUid":"cloudwatch-1",
            "region":"us-east-1", "logGroups":["/aws/lambda/example"],
            "queryString":"fields @timestamp | limit 10", "limit":10,
        }))
        .unwrap()
    }

    fn cleanup_fixture() -> Cleanup {
        let input = cleanup_test_input();
        let request = CloudWatchRequest::new(&input).unwrap();
        let client = Arc::new(
            JsonHttp::anonymous(
                "https://grafana.com",
                true,
                None,
                reqwest::header::HeaderMap::new(),
            )
            .unwrap(),
        );
        Cleanup::new(client, &request, "query-1")
    }

    #[test]
    fn cleanup_request_is_bounded_to_live_query_state() {
        let mut cleanup = cleanup_fixture();
        let stop = cleanup.stop_query_request().unwrap();
        assert_eq!(stop.model["subtype"], "StopQuery");
        assert_eq!(stop.model["queryId"], "query-1");
        cleanup.finished = true;
        assert!(cleanup.stop_query_request().is_none());
    }
}
