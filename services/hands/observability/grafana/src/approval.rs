//! MCP Apps consent card. This is a presentation surface, not a bypass of
//! owner policy or a substitute for provider confirmation and RBAC.
use rmcp::model::{MetaObject, Resource, ResourceContents, Tool, ToolAnnotations};
use serde_json::json;

pub(crate) const URI: &str = crate::consent::APPROVAL_URI;
const HTML: &str = include_str!("approval.html");
const MIME: &str = "text/html;profile=mcp-app";

fn meta(value: serde_json::Value) -> MetaObject {
    MetaObject(
        value
            .as_object()
            .expect("fixed Grafana UI metadata")
            .clone(),
    )
}

pub(crate) fn tool_meta() -> MetaObject {
    meta(json!({
        "ui":{"resourceUri":URI},
        "openai/outputTemplate":URI
    }))
}
fn finish_tool_schema() -> serde_json::Value {
    json!({
        "type":"object",
        "properties":{
            "nonce":{"type":"string","pattern":"^grafana_[0-9a-f]{32}$","description":"Widget-only one-use approval challenge"},
            "decision":{"type":"string","enum":["approve","decline"]}
        },
        "required":["nonce","decision"],
        "additionalProperties":false
    })
}

pub(crate) fn finish_tool() -> Tool {
    let schema = finish_tool_schema();
    Tool::new(
        crate::consent::APPROVAL_TOOL,
        "Complete or decline one pending Grafana action from the in-chat consent card. The one-time nonce is delivered only to the app widget.",
        schema.as_object().expect("fixed approval schema").clone(),
    )
    .with_annotations(ToolAnnotations::new().read_only(false).destructive(true))
    .with_meta(meta(json!({
        "ui":{"visibility":["app"]},
        "openai/visibility":"private",
        "openai/widgetAccessible":true
    })))
}
pub(crate) fn resource() -> Resource {
    Resource::new(URI, "Grafana write confirmation")
        .with_mime_type(MIME)
        .with_size(HTML.len() as u64)
        .with_meta(meta(json!({
            "ui":{"csp":{"connectDomains":[],"resourceDomains":[],"frameDomains":[],"baseUriDomains":[]}},
            "openai/ui":{"availableDisplayModes":["inline"]}
        })))
}
pub(crate) fn contents() -> ResourceContents {
    ResourceContents::text(HTML, URI)
        .with_mime_type(MIME)
        .with_meta(meta(json!({
            "ui":{"csp":{"connectDomains":[],"resourceDomains":[],"frameDomains":[],"baseUriDomains":[]}},
            "openai/ui":{"availableDisplayModes":["inline"]}
        })))
}
