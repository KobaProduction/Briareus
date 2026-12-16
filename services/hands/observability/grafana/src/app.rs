//! A small, self-contained MCP App for native Grafana data frames.
//! Sources are an explicit read-only allowlist, not a general tool dispatcher.
use crate::{
    grafana::{GrafanaApi, invalid},
    queries::{LokiQuery, PrometheusQuery},
};
use briareus_hand_core::{AccountDirectory, HandError};
use rmcp::model::{MetaObject, Resource, ResourceContents};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub const URI: &str = "ui://grafana/app.html";
const MIME: &str = "text/html;profile=mcp-app";
const HTML: &str = include_str!("app.html");
pub fn tool_meta() -> MetaObject {
    MetaObject(
        json!({"ui":{"resourceUri":URI}})
            .as_object()
            .unwrap()
            .clone(),
    )
}
fn resource_meta() -> MetaObject {
    MetaObject(json!({"ui":{"csp":{"connectDomains":[],"resourceDomains":[],"frameDomains":[],"baseUriDomains":[]}}}).as_object().unwrap().clone())
}
pub fn resource() -> Resource {
    Resource::new(URI, "Grafana native frames")
        .with_mime_type(MIME)
        .with_size(HTML.len() as u64)
        .with_meta(resource_meta())
}
pub fn contents() -> ResourceContents {
    ResourceContents::text(HTML, URI)
        .with_mime_type(MIME)
        .with_meta(resource_meta())
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    #[serde(rename = "query_prometheus")]
    Prometheus,
    #[serde(rename = "query_loki_logs")]
    Loki,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenderApp {
    #[serde(rename = "account_id")]
    pub account_id: String,
    tool_name: Source,
    arguments: serde_json::Map<String, Value>,
}
const PROMETHEUS_APP_ARGUMENTS: &[&str] = &[
    "datasourceUid",
    "expr",
    "startTime",
    "endTime",
    "stepSeconds",
    "queryType",
];
const LOKI_APP_ARGUMENTS: &[&str] = &[
    "datasourceUid",
    "logql",
    "startRfc3339",
    "endRfc3339",
    "limit",
    "direction",
    "queryType",
    "stepSeconds",
];

fn allowed_source_arguments(source: &Source) -> &'static [&'static str] {
    match source {
        Source::Prometheus => PROMETHEUS_APP_ARGUMENTS,
        Source::Loki => LOKI_APP_ARGUMENTS,
    }
}

fn validate_render_app_arguments(
    account: &str,
    source: &Source,
    arguments: &serde_json::Map<String, Value>,
) -> Result<(), HandError> {
    if arguments.contains_key("account_id")
        || arguments.contains_key("orgId")
        || arguments.len() > 12
    {
        return Err(invalid(
            "account_id belongs on the outer request; no nested organization override",
        ));
    }
    let allowed = allowed_source_arguments(source);
    if arguments.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid("unsupported app source argument"));
    }
    if account.is_empty() {
        return Err(invalid("account_id required"));
    }
    Ok(())
}

impl<D: AccountDirectory> GrafanaApi<D> {
    async fn render_prometheus_source(
        &self,
        account: &str,
        mut arguments: serde_json::Map<String, Value>,
    ) -> Result<Value, HandError> {
        arguments.insert("account_id".into(), json!(account));
        let query: PrometheusQuery = serde_json::from_value(Value::Object(arguments))
            .map_err(|_| invalid("invalid Prometheus arguments"))?;
        self.prometheus_query(&query).await
    }

    async fn render_loki_source(
        &self,
        account: &str,
        mut arguments: serde_json::Map<String, Value>,
    ) -> Result<Value, HandError> {
        arguments.insert("account_id".into(), json!(account));
        let query: LokiQuery = serde_json::from_value(Value::Object(arguments))
            .map_err(|_| invalid("invalid Loki arguments"))?;
        self.loki_query(&query).await
    }

    async fn render_source(
        &self,
        input: &RenderApp,
        arguments: serde_json::Map<String, Value>,
    ) -> Result<(&'static str, Value), HandError> {
        match input.tool_name {
            Source::Prometheus => Ok((
                "query_prometheus",
                self.render_prometheus_source(&input.account_id, arguments)
                    .await?,
            )),
            Source::Loki => Ok((
                "query_loki_logs",
                self.render_loki_source(&input.account_id, arguments)
                    .await?,
            )),
        }
    }

    pub async fn render_app(&self, input: &RenderApp) -> Result<Value, HandError> {
        let arguments = input.arguments.clone();
        validate_render_app_arguments(&input.account_id, &input.tool_name, &arguments)?;
        let (source, data) = self.render_source(input, arguments).await?;
        if data.to_string().len() > 1024 * 1024 {
            return Err(invalid("result too large for App; narrow the query"));
        }
        Ok(json!({"source":source,"data":data}))
    }
}
