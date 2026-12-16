//! Explicitly projected GET routes, not a bypass around typed provider tools.
use crate::grafana::{GrafanaApi, invalid, metadata, uid};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApiRequest {
    pub account_id: String,
    endpoint: String,
    method: Option<String>,
    body: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    jq: Option<String>,
}
fn fields(v: &Value, keys: &[&str]) -> Result<Value, HandError> {
    let obj = v.as_object().ok_or(HandError::InvalidResponse)?;
    Ok(Value::Object(
        keys.iter()
            .filter_map(|k| obj.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    ))
}
fn supported_selector_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn select(v: Value, jq: Option<&str>) -> Result<Value, HandError> {
    let Some(s) = jq.filter(|s| *s != ".") else {
        return Ok(v);
    };
    if s.len() > 512 || !s.starts_with('.') {
        return Err(invalid(
            "only simple jq-style object field paths are supported",
        ));
    }
    let mut current = &v;
    for key in s[1..].split('.') {
        if !supported_selector_key(key) {
            return Err(invalid("unsupported field selector"));
        }
        current = current.get(key).unwrap_or(&Value::Null);
    }
    Ok(current.clone())
}
fn validate_api_request(input: &ApiRequest) -> Result<(), HandError> {
    if input
        .method
        .as_deref()
        .is_some_and(|method| !method.eq_ignore_ascii_case("GET"))
        || input.body.is_some()
        || !input.headers.is_empty()
    {
        return Err(invalid(
            "only allowlisted GET requests without custom headers or body",
        ));
    }
    if input.endpoint.len() > 1024
        || !input.endpoint.starts_with("/api/")
        || input.endpoint.contains(['%', '?', '#', '\\'])
    {
        return Err(invalid("canonical relative API path required"));
    }
    Ok(())
}

fn api_segments(endpoint: &str) -> Vec<&str> {
    endpoint[1..].split('/').collect()
}

fn allowlisted_projection(path: &[&str]) -> Result<&'static [&'static str], HandError> {
    match path {
        ["api", "health"] => Ok(&["database", "version", "commit"]),
        ["api", "org"] => Ok(&["id", "name"]),
        ["api", "folders", id] => {
            uid(id)?;
            Ok(&["id", "uid", "title", "parentUid", "version", "url"])
        }
        ["api", "datasources", "uid", id] => {
            uid(id)?;
            Ok(&[])
        }
        _ => Err(invalid(
            "route not allowlisted; use dedicated typed Grafana tools",
        )),
    }
}

fn project_api_response(body: &Value, projection: &[&str]) -> Result<Value, HandError> {
    if projection.is_empty() {
        metadata(body)
    } else {
        fields(body, projection)
    }
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn api_request(&self, input: &ApiRequest) -> Result<Value, HandError> {
        validate_api_request(input)?;
        let path = api_segments(&input.endpoint);
        let projection = allowlisted_projection(&path)?;
        select(json!({}), input.jq.as_deref())?;
        let segments = path
            .iter()
            .map(|segment| briareus_hand_core::http::ApiSegment::Literal(segment))
            .collect::<Vec<_>>();
        let response = self
            .client(&input.account_id)
            .await?
            .json_response(Method::GET, &segments, &[], None)
            .await?;
        let data = project_api_response(&response.body, projection)?;
        Ok(json!({
            "status":response.status, "data":select(data, input.jq.as_deref())?,
        }))
    }
}
