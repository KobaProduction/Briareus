//! Opt-in help for Hands. The Hand resolves names against its
//! published catalog. The guide is bundled locally and never loaded from a caller path.
use rmcp::{
    ErrorData,
    model::{Resource, ResourceContents, Tool, ToolAnnotations},
};
use serde_json::{Map, Value, json};

pub const TOOL: &str = "get_help";
pub const FIRST: &str = "read_skill_first";

pub struct Guide {
    pub uri: &'static str,
    pub markdown: &'static str,
}

impl Guide {
    pub fn resource(&self) -> Resource {
        Resource::new(self.uri, "SKILL.md")
            .with_mime_type("text/markdown")
            .with_size(self.markdown.len() as u64)
    }

    pub fn read(&self, uri: &str) -> Result<ResourceContents, ErrorData> {
        if uri != self.uri {
            return Err(ErrorData::resource_not_found("Unknown guide", None));
        }
        Ok(ResourceContents::text(self.markdown, self.uri).with_mime_type("text/markdown"))
    }

    /// Keep client-specific transports out of the owner's help lookup.
    pub fn resolve(
        &self,
        args: &Map<String, Value>,
        lookup: impl FnOnce(&str, Option<&str>) -> Result<Value, ErrorData>,
    ) -> Result<Value, ErrorData> {
        if args.is_empty() {
            return Ok(json!({"uri":self.uri,"guide":self.markdown}));
        }
        if args
            .keys()
            .any(|key| !matches!(key.as_str(), "tool" | "operation"))
        {
            return Err(invalid());
        }
        let tool = selector(args.get("tool").ok_or_else(invalid)?)?;
        let operation = args.get("operation").map(selector).transpose()?;
        lookup(tool, operation)
    }
}

fn invalid() -> ErrorData {
    ErrorData::invalid_params(
        "Use {} for the guide, or an exact tool name and optional operation",
        None,
    )
}

fn selector(value: &Value) -> Result<&str, ErrorData> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.trim() == *s)
        .ok_or_else(invalid)
}

pub fn first_tool() -> Tool {
    Tool::new(
        FIRST,
        "Read this first before using this MCP. Returns the built-in agent skill and enabled personal instructions. No arguments. Use get_help for individual operations.",
        Map::from_iter([
            ("type".into(), json!("object")),
            ("additionalProperties".into(), json!(false)),
            ("properties".into(), json!({})),
        ]),
    ).with_annotations(ToolAnnotations::new().read_only(true).destructive(false).open_world(false))
}

pub fn tool() -> Tool {
    Tool::new(
        TOOL,
        "Read the built-in guide and your personal preferences. Pass a tool and optional operation for exact inputs and hints. Never executes the selected tool.",
        Map::from_iter([
            ("type".into(), json!("object")),
            ("additionalProperties".into(), json!(false)),
            ("properties".into(), json!({

                "tool":{"type":"string","minLength":1,"maxLength":128,"description":"Exact published tool name."},
                "operation":{"type":"string","minLength":1,"maxLength":128,"description":"Exact variant of the specified tool. Requires tool."}
            })),
        ]),
    )
    .with_annotations(ToolAnnotations::new().read_only(true).destructive(false).open_world(false))
}
