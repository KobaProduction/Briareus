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
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(invalid("unsupported field selector"));
        }
        current = current.get(key).unwrap_or(&Value::Null);
    }
    Ok(current.clone())
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn api_request(&self, p: &ApiRequest) -> Result<Value, HandError> {
        if p.method
            .as_deref()
            .is_some_and(|s| !s.eq_ignore_ascii_case("GET"))
            || p.body.is_some()
            || !p.headers.is_empty()
        {
            return Err(invalid(
                "only allowlisted GET requests without custom headers or body",
            ));
        }
        if p.endpoint.len() > 1024
            || !p.endpoint.starts_with("/api/")
            || p.endpoint.contains(['%', '?', '#', '\\'])
        {
            return Err(invalid("canonical relative API path required"));
        }
        let path = p.endpoint[1..].split('/').collect::<Vec<_>>();
        let projection = match path.as_slice() {
            ["api", "health"] => &["database", "version", "commit"][..],
            ["api", "org"] => &["id", "name"][..],
            ["api", "folders", id] => {
                uid(id)?;
                &["id", "uid", "title", "parentUid", "version", "url"][..]
            }
            ["api", "datasources", "uid", id] => {
                uid(id)?;
                &[][..]
            }
            _ => {
                return Err(invalid(
                    "route not allowlisted; use dedicated typed Grafana tools",
                ));
            }
        };
        // Validate selector before making any request.
        select(json!({}), p.jq.as_deref())?;
        let segments = path
            .iter()
            .map(|s| briareus_hand_core::http::ApiSegment::Literal(s))
            .collect::<Vec<_>>();
        let response = self
            .client(&p.account_id)
            .await?
            .json_response(Method::GET, &segments, &[], None)
            .await?;
        let data = response.body;
        let data = if projection.is_empty() {
            metadata(&data)?
        } else {
            fields(&data, projection)?
        };
        Ok(json!({"status":response.status,"data":select(data,p.jq.as_deref())?}))
    }
}
