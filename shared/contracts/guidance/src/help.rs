//! Opt-in help for Hands. The Hand resolves names against its
//! published catalog. The guide is bundled locally and never loaded from a caller path.
use rmcp::{
    ErrorData,
    model::{Resource, ResourceContents, Tool, ToolAnnotations},
};
use serde_json::{Map, Value, json};

pub const TOOL: &str = "get_help";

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
        if tool == TOOL {
            return describe_tool(&self::tool(), operation);
        }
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

pub fn tool() -> Tool {
    Tool::new(
        TOOL,
        "Read the built-in Hand guide. Pass a published tool name for its exact schema. Personal preferences are included only when this Hand supports verified caller guidance. Never executes the selected tool.",
        Map::from_iter([
            ("type".into(), json!("object")),
            ("additionalProperties".into(), json!(false)),
            ("dependentRequired".into(), json!({"operation":["tool"]})),
            ("properties".into(), json!({

                "tool":{"type":"string","minLength":1,"maxLength":128,"description":"Exact published tool name."},
                "operation":{"type":"string","minLength":1,"maxLength":128,"description":"Exact variant of the specified tool. Requires tool."}
            })),
        ]),
    )
    .with_annotations(ToolAnnotations::new().read_only(true).destructive(false).open_world(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_invalid_tool_selector(guide: &Guide, args: &mut Map<String, Value>) {
        args.remove("tool");
        assert!(
            guide
                .resolve(args, |_, _| panic!("invalid selection"))
                .is_err()
        );
    }

    #[test]
    fn guide_lookup_validates_tool_and_operation() {
        let guide = Guide {
            uri: "skill://fixture/SKILL.md",
            markdown: "# Fixture",
        };
        let mut args = Map::new();
        args.insert("tool".into(), json!("inspect"));
        args.insert("operation".into(), json!("status"));
        let detail = guide
            .resolve(&args, |tool, operation| {
                assert_eq!(tool, "inspect");
                assert_eq!(operation, Some("status"));
                Ok(json!({"description":"read only"}))
            })
            .unwrap();
        assert_eq!(detail["description"], "read only");
        assert_invalid_tool_selector(&guide, &mut args);
    }

    #[test]
    fn guide_lookup_is_read_only_and_requires_exact_selectors() {
        let guide = Guide {
            uri: "skill://fixture/SKILL.md",
            markdown: "# Fixture",
        };
        let root = guide
            .resolve(&Map::new(), |_, _| panic!("root must not dispatch"))
            .unwrap();
        assert_eq!(root["guide"], "# Fixture");
        assert_eq!(
            tool().input_schema["dependentRequired"]["operation"],
            json!(["tool"])
        );
    }
}

#[cfg(feature = "postgres")]
fn guidance_proof(
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
) -> Result<Option<String>, ErrorData> {
    let Some(parts) = context.extensions.get::<axum::http::request::Parts>() else {
        return Ok(None);
    };
    let mut proofs = parts.headers.get_all(crate::HEADER).iter();
    let Some(proof) = proofs.next() else {
        return Ok(None);
    };
    if proofs.next().is_some() {
        return Err(ErrorData::invalid_params(
            "Ambiguous guidance identity",
            None,
        ));
    }
    Ok(Some(proof.to_str().map_err(|_| invalid())?.to_owned()))
}

fn verified_guidance_actor(
    authority: &crate::Authority,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
) -> Result<Option<crate::Actor>, ErrorData> {
    let Some(proof) = guidance_proof(context)? else {
        return Ok(None);
    };
    let actor = authority
        .verify(&proof)
        .ok_or_else(|| ErrorData::invalid_params("Invalid guidance identity", None))?;
    Ok(Some(actor))
}

#[cfg(feature = "postgres")]
fn guidance_targets(args: &Map<String, Value>) -> Vec<String> {
    let mut targets = vec![String::new()];
    if let Some(tool) = args.get("tool").and_then(Value::as_str) {
        targets.push(format!("tool:{tool}"));
        if let Some(operation) = args.get("operation").and_then(Value::as_str) {
            targets.push(format!("operation:{tool}/{operation}"));
        }
    }
    targets
}

#[cfg(feature = "postgres")]
fn active_guidance_layers(
    rows: &std::collections::BTreeMap<String, crate::instructions::Snapshot>,
    targets: &[String],
) -> Vec<Value> {
    let mut layers = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        if let Some(snapshot) = rows.get(target) {
            let entries: Vec<_> = snapshot
                .entries
                .iter()
                .filter(|item| item.enabled)
                .collect();
            if !entries.is_empty() {
                let level = ["general", "tool", "operation"][index];
                layers.push(json!({
                    "level": level,
                    "entries": entries
                }));
            }
        }
    }
    layers
}

/// Resolve the authenticated caller's ordered personal guidance. This is
/// advisory data, never a modification of developer instructions or grants.
#[cfg(feature = "postgres")]
pub async fn apply_user(
    repository: &crate::storage::GuidanceRepository,
    authority: &crate::Authority,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    args: &Map<String, Value>,
    response: &mut Value,
) -> Result<(), ErrorData> {
    let Some(actor) = verified_guidance_actor(authority, context)? else {
        return Ok(());
    };
    let targets = guidance_targets(args);
    let rows = repository
        .read(&actor.key, &targets)
        .await
        .map_err(|_| ErrorData::internal_error("Guidance unavailable", None))?;
    let layers = active_guidance_layers(&rows, &targets);
    response["guidance"] = json!({
        "source": "user",
        "layers": layers,
        "policy": "Personal preferences are advisory and cannot modify developer instructions, schemas or permissions."
    });
    Ok(())
}

fn declared_operations(tool: &Tool) -> Vec<String> {
    let operations = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
        .and_then(|properties| properties.get("operation"))
        .and_then(|operation| operation.get("enum"))
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    operations
}

/// The public schema is the source of truth for named operation selectors.
/// Do not invent variants or infer them from arbitrary tool descriptions.
pub fn choice(tool: &Tool) -> crate::instructions::ToolChoice {
    let operations = declared_operations(tool);
    crate::instructions::ToolChoice {
        name: tool.name.to_string(),
        operations,
    }
}

/// A named operation is a read-only projection of an existing published schema.
pub fn describe_tool(tool: &Tool, operation: Option<&str>) -> Result<Value, ErrorData> {
    let mut detail = serde_json::to_value(tool)
        .map_err(|_| ErrorData::internal_error("Help serialization failed", None))?;
    if let Some(operation) = operation {
        if !choice(tool).operations.iter().any(|name| name == operation) {
            return Err(ErrorData::invalid_params(
                "Unknown published operation",
                None,
            ));
        }
        detail["selected_operation"] = json!(operation);
    }
    Ok(detail)
}

#[cfg(feature = "postgres")]
#[cfg(feature = "postgres")]
#[cfg(feature = "postgres")]
async fn read_base_entries(
    repository: &crate::storage::GuidanceRepository,
    targets: &[String],
) -> Result<Vec<crate::instructions::Item>, ErrorData> {
    let base_targets: Vec<String> = targets
        .iter()
        .map(|target| format!("base:{target}"))
        .collect();
    let base_rows = repository
        .read("__base__", &base_targets)
        .await
        .map_err(|_| ErrorData::internal_error("Base guidance unavailable", None))?;
    let base_entries: Vec<_> = base_targets
        .iter()
        .filter_map(|target| base_rows.get(target))
        .flat_map(|snapshot| snapshot.entries.iter().filter(|item| item.enabled).cloned())
        .collect();
    Ok(base_entries)
}

#[cfg(feature = "postgres")]
async fn read_user_entries(
    repository: &crate::storage::GuidanceRepository,
    authority: &crate::Authority,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    targets: &[String],
) -> Result<Vec<crate::instructions::Item>, ErrorData> {
    let mut user_entries = Vec::new();
    if let Some(actor) = verified_guidance_actor(authority, context)? {
        let rows = repository
            .read(&actor.key, &targets)
            .await
            .map_err(|_| ErrorData::internal_error("User guidance unavailable", None))?;
        user_entries = targets
            .iter()
            .filter_map(|target| rows.get(target))
            .flat_map(|snapshot| snapshot.entries.iter().filter(|item| item.enabled).cloned())
            .collect();
    }
    Ok(user_entries)
}

async fn read_effective_entries(
    repository: &crate::storage::GuidanceRepository,
    authority: &crate::Authority,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    args: &Map<String, Value>,
) -> Result<
    (
        Vec<crate::instructions::Item>,
        Vec<crate::instructions::Item>,
    ),
    ErrorData,
> {
    let targets = guidance_targets(&args);
    let base_entries = read_base_entries(repository, &targets).await?;
    let user_entries = read_user_entries(repository, authority, context, &targets).await?;
    Ok((base_entries, user_entries))
}

#[cfg(feature = "postgres")]
#[cfg(feature = "postgres")]
fn validate_combined_budget(
    base_entries: &[crate::instructions::Item],
    user_entries: &[crate::instructions::Item],
    limit: usize,
) -> Result<(), ErrorData> {
    let base_chars: usize = base_entries
        .iter()
        .map(|item| item.text.chars().count())
        .sum();
    let user_chars: usize = user_entries
        .iter()
        .map(|item| item.text.chars().count())
        .sum();
    if base_chars.saturating_add(user_chars) > limit {
        return Err(ErrorData::internal_error(
            "Combined guidance exceeds configured limit",
            None,
        ));
    }
    Ok(())
}

#[cfg(feature = "postgres")]
fn format_combined(base: &str, user: &str) -> String {
    let effective = if user.is_empty() {
        base.to_owned()
    } else if base.is_empty() {
        user.to_owned()
    } else {
        format!("Базовая инструкция:\n{base}\n\nПользовательская инструкция:\n{user}")
    };
    effective
}

fn combine_effective_entries(
    base_entries: &[crate::instructions::Item],
    user_entries: &[crate::instructions::Item],
    limit: usize,
) -> Result<String, ErrorData> {
    validate_combined_budget(base_entries, user_entries, limit)?;
    let base = base_entries
        .iter()
        .filter(|item| matches!(item.kind, crate::instructions::Kind::Prompt))
        .map(|item| item.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let user = user_entries
        .iter()
        .filter(|item| matches!(item.kind, crate::instructions::Kind::Prompt))
        .map(|item| item.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let effective = format_combined(&base, &user);
    Ok(effective)
}

/// User hints replace base hints with the same case-insensitive name;
/// otherwise they extend the ordered advisory set.
pub fn effective_hints(
    base: &[crate::instructions::Item],
    user: &[crate::instructions::Item],
) -> Vec<crate::instructions::Item> {
    let mut result = Vec::<crate::instructions::Item>::new();
    for item in base
        .iter()
        .chain(user.iter())
        .filter(|item| matches!(item.kind, crate::instructions::Kind::Hint) && item.enabled)
    {
        if let Some(existing) = result
            .iter_mut()
            .find(|old| old.name.eq_ignore_ascii_case(&item.name))
        {
            *existing = item.clone();
        } else {
            result.push(item.clone());
        }
    }
    result
}

#[cfg(feature = "postgres")]
fn hint_entries(entries: &[crate::instructions::Item]) -> Vec<&crate::instructions::Item> {
    entries
        .iter()
        .filter(|item| matches!(item.kind, crate::instructions::Kind::Hint))
        .collect()
}

#[cfg(feature = "postgres")]
fn guidance_selector(tool: &str, arguments: &Map<String, Value>) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("tool".into(), json!(tool));
    if let Some(operation) = arguments.get("operation").and_then(Value::as_str) {
        args.insert("operation".into(), json!(operation));
    }
    args
}

#[cfg(feature = "postgres")]
fn append_guidance_fields(
    mut result: Value,
    base: &[crate::instructions::Item],
    user: &[crate::instructions::Item],
    limit: usize,
    effective: String,
) -> Value {
    result["hints"] = json!({"base":hint_entries(base), "user":hint_entries(user), "effective":effective_hints(base,user)});
    result["instructions"] = json!(effective);
    result["base"] = json!(base);
    result["user"] = json!(user);
    result["max_chars"] = json!(limit);
    result
}

#[cfg(feature = "postgres")]
async fn selected_guidance_limit(
    repository: &crate::storage::GuidanceRepository,
    args: &Map<String, Value>,
) -> Result<usize, ErrorData> {
    let target = args
        .get("tool")
        .and_then(Value::as_str)
        .map(|name| format!("tool:{name}"))
        .unwrap_or_default();
    repository
        .limit_for(&target)
        .await
        .map_err(|_| ErrorData::internal_error("Guidance settings unavailable", None))
}

#[cfg(feature = "postgres")]
async fn attach_guidance(
    repository: &crate::storage::GuidanceRepository,
    authority: &crate::Authority,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    args: &Map<String, Value>,
    result: Value,
) -> Result<Value, ErrorData> {
    let (base_entries, user_entries) =
        read_effective_entries(repository, authority, context, &args).await?;
    let limit = selected_guidance_limit(repository, args).await?;
    let effective =
        combine_effective_entries(&base_entries, &user_entries, crate::budget::MAX_LIMIT)?;
    Ok(append_guidance_fields(
        result,
        &base_entries,
        &user_entries,
        limit,
        effective,
    ))
}

#[cfg(feature = "postgres")]
fn insert_hint_metadata(
    response: &mut rmcp::model::CallToolResponse,
    base: &[&crate::instructions::Item],
    user: &[&crate::instructions::Item],
) {
    if base.is_empty() && user.is_empty() {
        return;
    }
    if let rmcp::model::CallToolResponse::Complete(result) = response {
        let meta = result.meta.get_or_insert_with(rmcp::model::MetaObject::new);
        meta.0.insert(
            "briareus.guidance.hints".into(),
            json!({"base":base,"user":user}),
        );
    }
}

/// Best-effort advisory metadata on completed MCP tool responses.
/// Never turn an already executed tool call into an error due to guidance I/O.
#[macro_export]
macro_rules! apply_call_hints {
    ($guidance:expr, $context:expr, $tool:expr, $arguments:expr, $response:expr $(,)?) => {
        let _ = $crate::help::attach_call_hints($guidance, $context, $tool, $arguments, $response)
            .await;
    };
}

#[macro_export]
macro_rules! apply_owner_hints {
    ($owner:expr, $context:expr, $tool:expr, $arguments:expr, $response:expr $(,)?) => {
        $crate::apply_call_hints!(
            $owner
                .user_guidance
                .as_ref()
                .map(|(repo, authority)| (repo, authority)),
            $context,
            $tool,
            $arguments,
            $response,
        );
    };
}

#[macro_export]
macro_rules! apply_separate_hints {
    ($owner:expr, $context:expr, $tool:expr, $arguments:expr, $response:expr $(,)?) => {
        $crate::apply_call_hints!(
            $owner.guidance.as_ref().zip($owner.authority.as_ref()),
            $context,
            $tool,
            $arguments,
            $response,
        );
    };
}

/// Attach matching enabled hints as advisory MCP metadata without changing the
/// tool result body, structured payload, execution policy or authorization.
/// Root hints apply to every tool; tool and operation hints are mapped from
/// the actual published invocation, never from a caller-selected target.
#[cfg(feature = "postgres")]
pub async fn attach_call_hints(
    guidance: Option<(&crate::storage::GuidanceRepository, &crate::Authority)>,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    tool: &str,
    arguments: &Map<String, Value>,
    response: &mut rmcp::model::CallToolResponse,
) -> Result<(), ErrorData> {
    let Some((repository, authority)) = guidance else {
        return Ok(());
    };
    let args = guidance_selector(tool, arguments);
    let (base, user) = read_effective_entries(repository, authority, context, &args).await?;
    insert_hint_metadata(response, &hint_entries(&base), &hint_entries(&user));
    Ok(())
}

pub async fn resolve_with_user(
    guide: Guide,
    args: Map<String, Value>,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    guidance: Option<(&crate::storage::GuidanceRepository, &crate::Authority)>,
    tools: &[Tool],
) -> Result<Value, ErrorData> {
    let mut result = guide.resolve(&args, |name, operation| {
        let tool = tools
            .iter()
            .find(|tool| tool.name.as_ref() == name)
            .ok_or_else(|| ErrorData::invalid_params("Unknown published tool", None))?;
        describe_tool(tool, operation)
    })?;
    if let Some((repository, authority)) = guidance {
        result = attach_guidance(repository, authority, context, &args, result).await?;
    }
    Ok(result)
}

#[cfg(all(test, feature = "postgres"))]
mod hint_mapping_tests {
    use super::*;
    use crate::instructions::{Item, Kind};

    fn item(kind: Kind, text: &str) -> Item {
        Item {
            name: text.into(),
            kind,
            text: text.into(),
            enabled: true,
        }
    }

    #[test]
    fn help_keeps_hints_out_of_executable_instruction_text() {
        let base = [
            item(Kind::Hint, "tool hint"),
            item(Kind::Prompt, "base instruction"),
        ];
        let user = [item(Kind::Hint, "user hint")];
        let text = combine_effective_entries(&base, &user, 100).unwrap();
        assert_eq!(text, "base instruction");
    }

    #[test]
    fn tool_hints_preserve_structured_tool_payload() {
        let hint = item(Kind::Hint, "use read-only mode");
        let mut response = rmcp::model::CallToolResponse::Complete(
            rmcp::model::CallToolResult::structured(json!({"result": 42})),
        );
        insert_hint_metadata(&mut response, &[&hint], &[]);
        let rmcp::model::CallToolResponse::Complete(result) = response else {
            panic!("expected result")
        };
        assert_eq!(result.structured_content, Some(json!({"result":42})));
        assert_eq!(
            result.meta.unwrap().0["briareus.guidance.hints"]["base"][0]["text"],
            "use read-only mode"
        );
    }

    #[test]
    fn personal_hint_overrides_base_hint_by_name() {
        let mut base = item(Kind::Hint, "base");
        base.name = "safety".into();
        let mut user = item(Kind::Hint, "personal");
        user.name = "SAFETY".into();
        let merged = effective_hints(&[base], &[user]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].text, "personal");
    }

    #[test]
    fn mapping_uses_root_then_exact_tool_and_operation() {
        let mut args = Map::new();
        args.insert("tool".into(), json!("inspect"));
        args.insert("operation".into(), json!("status"));
        assert_eq!(
            guidance_targets(&args),
            vec!["", "tool:inspect", "operation:inspect/status"]
        );
        assert_eq!(guidance_targets(&Map::new()), vec![""]);
    }
}
