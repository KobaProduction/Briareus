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
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn render_app(&self, p: &RenderApp) -> Result<Value, HandError> {
        let mut args = p.arguments.clone();
        if args.contains_key("account_id") || args.contains_key("orgId") || args.len() > 12 {
            return Err(invalid(
                "account_id belongs on the outer request; no nested organization override",
            ));
        }
        let allowed: &[&str] = match p.tool_name {
            Source::Prometheus => &[
                "datasourceUid",
                "expr",
                "startTime",
                "endTime",
                "stepSeconds",
                "queryType",
            ],
            Source::Loki => &[
                "datasourceUid",
                "logql",
                "startRfc3339",
                "endRfc3339",
                "limit",
                "direction",
                "queryType",
                "stepSeconds",
            ],
        };
        if args.keys().any(|k| !allowed.contains(&k.as_str())) {
            return Err(invalid("unsupported app source argument"));
        }
        args.insert("account_id".into(), json!(p.account_id));
        let (source, data) = match p.tool_name {
            Source::Prometheus => {
                let q: PrometheusQuery = serde_json::from_value(Value::Object(args))
                    .map_err(|_| invalid("invalid Prometheus arguments"))?;
                ("query_prometheus", self.prometheus_query(&q).await?)
            }
            Source::Loki => {
                let q: LokiQuery = serde_json::from_value(Value::Object(args))
                    .map_err(|_| invalid("invalid Loki arguments"))?;
                ("query_loki_logs", self.loki_query(&q).await?)
            }
        };
        if data.to_string().len() > 1024 * 1024 {
            return Err(invalid("result too large for App; narrow the query"));
        }
        Ok(json!({"source":source,"data":data}))
    }
}
