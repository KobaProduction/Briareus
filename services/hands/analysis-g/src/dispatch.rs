//! Prepare a native request from a trusted engine descriptor.
//! The caller-facing facade selects descriptors; callers never supply URLs.
use std::{collections::BTreeMap, time::Duration};

use reqwest::Method;
use serde_json::Value;

use crate::engine::{Arguments, EngineError, NativeTool};

#[derive(Debug)]
pub struct NativeRequest {
    pub method: Method,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub body: Option<Arguments>,
    pub timeout: Duration,
}

fn program_selector(name: &str) -> bool {
    name == "program" || name.ends_with("_program") || name.starts_with("program_")
}

fn compatible(kind: &str, value: &Value) -> bool {
    match kind {
        "string" | "address" => value.is_string(),
        // Native fieldsJson accepts either serialized JSON or structured values.
        "json" => value.is_string() || value.is_object() || value.is_array(),
        "any" => true,
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

/// Synthetic rollback is advertised only for operations verified against the
/// unchanged Java implementation. Native explicit dry_run parameters retain
/// their own semantics.
pub(crate) fn supports_synthetic_dry_run(tool: &NativeTool) -> bool {
    tool.method == "POST"
        && matches!(tool.path.as_str(), "/set_comment" | "/batch_set_comments")
        && tool
            .params
            .iter()
            .any(|p| p.name == "program" && p.source == "query")
}

pub(crate) fn allows_empty(tool: &NativeTool, param: &crate::engine::NativeParam) -> bool {
    // The existing Java batch endpoint explicitly documents empty plate text
    // as a clear operation but omits allow_empty in its descriptor.
    param.allow_empty || (tool.path == "/batch_set_comments" && param.name == "plate_comment")
}

fn query_value(value: Value) -> String {
    match value {
        Value::String(text) => text,
        other => other.to_string(),
    }
}

impl NativeRequest {
    pub fn from_descriptor(
        tool: &NativeTool,
        mut args: Arguments,
        require_program: bool,
    ) -> Result<Self, EngineError> {
        if matches!(
            tool.path.as_str(),
            "/run_ghidra_script" | "/run_script_inline"
        ) {
            return Err(EngineError::Invalid(
                "script execution requires a managed job",
            ));
        }
        // The project_id has already been consumed by the project router.
        args.remove("project_id");
        let method = match tool.method.as_str() {
            "GET" => Method::GET,
            "POST" => Method::POST,
            _ => return Err(EngineError::Invalid("method")),
        };
        let mut query = BTreeMap::new();
        if method == Method::POST
            && !tool.params.iter().any(|param| param.name == "dry_run")
            && let Some(value) = args.remove("dry_run")
            && value.as_bool().ok_or(EngineError::Invalid("dry_run"))?
        {
            if !supports_synthetic_dry_run(tool) {
                return Err(EngineError::Invalid(
                    "native dry run not verified for this operation",
                ));
            }
            query.insert("dry_run".into(), "true".into());
        }
        let mut body = Arguments::new();
        let mut requested_timeout = 0;
        let mut batch_size = 1u64;
        for param in &tool.params {
            let value = args.remove(&param.name);
            let missing = value.as_ref().is_none_or(|v| {
                v.is_null() || (!allows_empty(tool, param) && v.as_str() == Some(""))
            });
            if missing {
                if param.required || (require_program && program_selector(&param.name)) {
                    return Err(EngineError::Invalid(
                        "missing required parameter or program selector",
                    ));
                }
                // Omit defaults: the Java endpoint owns them.
                continue;
            }
            let value = value.expect("checked presence");
            if require_program
                && program_selector(&param.name)
                && value.as_str().is_none_or(|name| name.trim().is_empty())
            {
                return Err(EngineError::Invalid("empty program selector"));
            }
            if !compatible(&param.kind, &value) {
                return Err(EngineError::Invalid("parameter type"));
            }
            if matches!(param.name.as_str(), "timeout" | "timeout_seconds") {
                let seconds = value.as_u64().ok_or(EngineError::Invalid("timeout"))?;
                if seconds > 1800 {
                    return Err(EngineError::Invalid(
                        "timeout exceeds direct request budget",
                    ));
                }
                requested_timeout = requested_timeout.max(seconds);
            }
            if tool.path == "/decompile_function" && param.name == "functions" {
                batch_size = value
                    .as_str()
                    .unwrap_or_default()
                    .split(',')
                    .filter(|item| !item.trim().is_empty())
                    .count()
                    .max(1) as u64;
            }
            match param.source.as_str() {
                "query" => {
                    query.insert(param.name.clone(), query_value(value));
                }
                "body" if method == Method::POST => {
                    body.insert(param.name.clone(), value);
                }
                _ => return Err(EngineError::Invalid("parameter source")),
            }
        }
        if !args.is_empty() {
            return Err(EngineError::Invalid("unknown parameter"));
        }
        let base = match tool.path.as_str() {
            "/decompile_function" => 75,
            "/import_file" => 300,
            _ => 120,
        };
        let budget = if tool.path == "/decompile_function" {
            let per_action = if requested_timeout == 0 {
                60
            } else {
                requested_timeout
            };
            let total = batch_size.saturating_mul(per_action).saturating_add(15);
            if total > 1815 {
                return Err(EngineError::Invalid(
                    "batch exceeds direct request budget; use a managed job",
                ));
            }
            base.max(total)
        } else {
            base.max(requested_timeout.saturating_add(15))
        };
        Ok(Self {
            method: method.clone(),
            path: tool.path.clone(),
            query,
            body: (method == Method::POST).then_some(body),
            timeout: Duration::from_secs(budget),
        })
    }
}
