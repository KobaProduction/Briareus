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

struct NativeBuild {
    method: Method,
    query: BTreeMap<String, String>,
    body: Arguments,
    timeout: u64,
    batch: u64,
}

fn request_method(tool: &NativeTool) -> Result<Method, EngineError> {
    match tool.method.as_str() {
        "GET" => Ok(Method::GET),
        "POST" => Ok(Method::POST),
        _ => Err(EngineError::Invalid("method")),
    }
}

fn request_target(tool: &NativeTool) -> Result<(), EngineError> {
    if matches!(
        tool.path.as_str(),
        "/run_ghidra_script" | "/run_script_inline"
    ) {
        return Err(EngineError::Invalid(
            "script execution requires a managed job",
        ));
    }
    Ok(())
}

fn missing_argument(
    tool: &NativeTool,
    param: &crate::engine::NativeParam,
    value: Option<&Value>,
) -> bool {
    value.is_none_or(|value| {
        value.is_null() || (!allows_empty(tool, param) && value.as_str() == Some(""))
    })
}

fn valid_param_value(
    param: &crate::engine::NativeParam,
    value: &Value,
    require_program: bool,
) -> Result<(), EngineError> {
    if require_program
        && program_selector(&param.name)
        && value.as_str().is_none_or(|name| name.trim().is_empty())
    {
        return Err(EngineError::Invalid("empty program selector"));
    }
    if !compatible(&param.kind, value) {
        return Err(EngineError::Invalid("parameter type"));
    }
    Ok(())
}

fn batch_timeout(tool: &NativeTool, requested: u64, batch: u64) -> Result<u64, EngineError> {
    let base = match tool.path.as_str() {
        "/decompile_function" => 75,
        "/import_file" => 300,
        _ => 120,
    };
    if tool.path != "/decompile_function" {
        return Ok(base.max(requested.saturating_add(15)));
    }
    let per_action = if requested == 0 { 60 } else { requested };
    let total = batch.saturating_mul(per_action).saturating_add(15);
    if total > 1815 {
        return Err(EngineError::Invalid(
            "batch exceeds direct request budget; use a managed job",
        ));
    }
    Ok(base.max(total))
}

impl NativeBuild {
    fn new(method: Method) -> Self {
        Self {
            method,
            query: BTreeMap::new(),
            body: Arguments::new(),
            timeout: 0,
            batch: 1,
        }
    }

    fn synthetic_dry_run(
        &mut self,
        tool: &NativeTool,
        args: &mut Arguments,
    ) -> Result<(), EngineError> {
        if self.method != Method::POST || tool.params.iter().any(|param| param.name == "dry_run") {
            return Ok(());
        }
        if let Some(value) = args.remove("dry_run")
            && value.as_bool().ok_or(EngineError::Invalid("dry_run"))?
        {
            if !supports_synthetic_dry_run(tool) {
                return Err(EngineError::Invalid(
                    "native dry run not verified for this operation",
                ));
            }
            self.query.insert("dry_run".into(), "true".into());
        }
        Ok(())
    }

    fn note_timeout(
        &mut self,
        param: &crate::engine::NativeParam,
        value: &Value,
    ) -> Result<(), EngineError> {
        if matches!(param.name.as_str(), "timeout" | "timeout_seconds") {
            let seconds = value.as_u64().ok_or(EngineError::Invalid("timeout"))?;
            if seconds > 1800 {
                return Err(EngineError::Invalid(
                    "timeout exceeds direct request budget",
                ));
            }
            self.timeout = self.timeout.max(seconds);
        }
        Ok(())
    }

    fn note_budget(
        &mut self,
        tool: &NativeTool,
        param: &crate::engine::NativeParam,
        value: &Value,
    ) -> Result<(), EngineError> {
        self.note_timeout(param, value)?;
        if tool.path == "/decompile_function" && param.name == "functions" {
            self.batch = value
                .as_str()
                .unwrap_or_default()
                .split(',')
                .filter(|item| !item.trim().is_empty())
                .count()
                .max(1) as u64;
        }
        Ok(())
    }

    fn add(
        &mut self,
        tool: &NativeTool,
        param: &crate::engine::NativeParam,
        value: Value,
        require_program: bool,
    ) -> Result<(), EngineError> {
        valid_param_value(param, &value, require_program)?;
        self.note_budget(tool, param, &value)?;
        match param.source.as_str() {
            "query" => {
                self.query.insert(param.name.clone(), query_value(value));
            }
            "body" if self.method == Method::POST => {
                self.body.insert(param.name.clone(), value);
            }
            _ => return Err(EngineError::Invalid("parameter source")),
        }
        Ok(())
    }

    fn finish(self, tool: &NativeTool) -> Result<NativeRequest, EngineError> {
        let budget = batch_timeout(tool, self.timeout, self.batch)?;
        Ok(NativeRequest {
            path: tool.path.clone(),
            body: (self.method == Method::POST).then_some(self.body),
            method: self.method,
            query: self.query,
            timeout: Duration::from_secs(budget),
        })
    }
}

fn populate_native_arguments(
    tool: &NativeTool,
    args: &mut Arguments,
    build: &mut NativeBuild,
    require_program: bool,
) -> Result<(), EngineError> {
    for param in &tool.params {
        let value = args.remove(&param.name);
        if missing_argument(tool, param, value.as_ref()) {
            if param.required || (require_program && program_selector(&param.name)) {
                return Err(EngineError::Invalid(
                    "missing required parameter or program selector",
                ));
            }
            continue;
        }
        build.add(
            tool,
            param,
            value.expect("checked presence"),
            require_program,
        )?;
    }
    Ok(())
}
impl NativeRequest {
    /// A fixed project-sweep operation: convert borrowed selector pairs into
    /// owned native arguments once before entering the durable worker journal.
    pub(crate) fn scoped(
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Arguments>,
        timeout: Duration,
    ) -> Self {
        Self {
            method,
            path: path.into(),
            query: query
                .iter()
                .map(|(key, value)| ((*key).into(), (*value).into()))
                .collect(),
            body,
            timeout,
        }
    }

    pub fn from_descriptor(
        tool: &NativeTool,
        mut args: Arguments,
        require_program: bool,
    ) -> Result<Self, EngineError> {
        request_target(tool)?;
        args.remove("project_id");
        let mut build = NativeBuild::new(request_method(tool)?);
        build.synthetic_dry_run(tool, &mut args)?;
        populate_native_arguments(tool, &mut args, &mut build, require_program)?;
        if !args.is_empty() {
            return Err(EngineError::Invalid("unknown parameter"));
        }
        build.finish(tool)
    }
}

#[cfg(test)]
mod scoped_request_tests {
    use super::*;

    #[test]
    fn scoped_request_owns_exact_native_selector_and_payload() {
        let payload = Arguments::from_iter([("verify_only".into(), Value::Bool(false))]);
        let call = NativeRequest::scoped(
            Method::POST,
            "/apply_firmware_uefi_types",
            &[("program", "/efi/a.elf")],
            Some(payload.clone()),
            Duration::from_secs(30),
        );
        assert_eq!(call.method, Method::POST);
        assert_eq!(call.path, "/apply_firmware_uefi_types");
        assert_eq!(
            call.query.get("program").map(String::as_str),
            Some("/efi/a.elf")
        );
        assert_eq!(call.body, Some(payload));
        assert_eq!(call.timeout, Duration::from_secs(30));
    }
}
