//! One reviewed, typed Java script submission to the Ghidra-owned managed job API.
//! No synchronous execution path, no script sandbox claims or mutation retry.
use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

type Arguments = Map<String, Value>;
pub const ROUTE_ID: &str = "typed_managed_script_job";
const INLINE: &str = "start_script_job";
const STORED: &str = "start_stored_script_job";

#[cfg(test)]
pub fn is_native_source(name: &str) -> bool {
    matches!(name, INLINE | STORED)
}

#[derive(Clone, Copy)]
pub struct SourceModes {
    pub inline: bool,
    pub stored: bool,
}

pub fn supported(names: &[String]) -> SourceModes {
    SourceModes {
        inline: names.iter().any(|name| name == INLINE),
        stored: names.iter().any(|name| name == STORED),
    }
}

pub fn public_name() -> &'static str {
    "start_managed_script_job"
}

pub fn tool(modes: SourceModes) -> Tool {
    let SourceModes { inline, stored } = modes;
    let mut kinds = Vec::new();
    if inline {
        kinds.push("inline");
    }
    if stored {
        kinds.push("stored");
    }
    let schema = tool_schema(kinds);
    Tool::new(
        public_name(),
        "Managed inline or exact-hash stored Java script job. Native Ghidra enforces script permissions; no dry-run or interrupt guarantee.",
        schema.as_object().unwrap().clone(),
    )
}

fn tool_schema(kinds: Vec<&'static str>) -> Value {
    json!({
        "type":"object", "additionalProperties":false,
        "required":["job_id","project_id","program","source"],
        "properties":{
            "job_id":{"type":"string","description":"Caller-generated durable UUID"},
            "project_id":{"type":"string"}, "program":{"type":"string"},
            "source":{"type":"object","additionalProperties":false,
                "required":["kind"],"properties":{
                    "kind":{"type":"string","enum":kinds},
                    "code":{"type":"string","description":"Explicitly reviewed Java source; not a sandbox"},
                    "script_name":{"type":"string"},
                    "source_sha256":{"type":"string"}
                }},
            "args":{"type":"string","description":"Native script args, preserved unchanged"},
            "timeout_seconds":{"type":"integer","minimum":1,"maximum":1800}
        }
    })
}

fn reject() -> ErrorData {
    ErrorData::invalid_params("Invalid managed Java script request; inspect help", None)
}

fn bounded(value: Value, max: usize, empty_allowed: bool) -> Result<Value, ErrorData> {
    if value
        .as_str()
        .is_some_and(|text| text.len() <= max && (empty_allowed || !text.trim().is_empty()))
    {
        Ok(value)
    } else {
        Err(reject())
    }
}

fn required(args: &mut Arguments, name: &str, max: usize) -> Result<Value, ErrorData> {
    bounded(args.remove(name).ok_or_else(reject)?, max, false)
}

fn source(modes: SourceModes, value: Value) -> Result<(String, Arguments), ErrorData> {
    let mut input = value.as_object().ok_or_else(reject)?.clone();
    let kind = required(&mut input, "kind", 8)?;
    let mut args = Arguments::new();
    let name = match kind.as_str() {
        Some("inline") if modes.inline => {
            args.insert("code".into(), required(&mut input, "code", 256 * 1024)?);
            INLINE
        }
        Some("stored") if modes.stored => {
            append_stored_source(&mut input, &mut args)?;
            STORED
        }
        _ => return Err(reject()),
    };
    if !input.is_empty() {
        return Err(reject());
    }
    Ok((name.into(), args))
}

fn append_stored_source(input: &mut Arguments, args: &mut Arguments) -> Result<(), ErrorData> {
    args.insert("script_name".into(), required(input, "script_name", 255)?);
    let hash = required(input, "source_sha256", 64)?;
    if !hash
        .as_str()
        .is_some_and(|text| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err(reject());
    }
    args.insert("source_sha256".into(), hash);
    Ok(())
}

/// The exact native job identity and script hash are forwarded without another runner.
pub fn route(mut input: Arguments, modes: SourceModes) -> Result<(String, Arguments), ErrorData> {
    let spec = input.remove("source").ok_or_else(reject)?;
    let (native_name, mut args) = source(modes, spec)?;
    append_required_scope(&mut input, &mut args)?;
    append_optional_scope(&mut input, &mut args)?;
    if !input.is_empty() {
        return Err(reject());
    }
    Ok((native_name, args))
}

fn append_required_scope(input: &mut Arguments, args: &mut Arguments) -> Result<(), ErrorData> {
    for key in ["job_id", "project_id", "program"] {
        let value = required(input, key, 512)?;
        if key == "job_id" && uuid::Uuid::parse_str(value.as_str().unwrap()).is_err() {
            return Err(reject());
        }
        args.insert(key.into(), value);
    }
    Ok(())
}

fn append_optional_scope(input: &mut Arguments, args: &mut Arguments) -> Result<(), ErrorData> {
    if let Some(value) = input.remove("args") {
        args.insert("args".into(), bounded(value, 4096, true)?);
    }
    if let Some(value) = input.remove("timeout_seconds") {
        if !value
            .as_u64()
            .is_some_and(|seconds| (1..=1800).contains(&seconds))
        {
            return Err(reject());
        }
        args.insert("timeout_seconds".into(), value);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH_MODES: SourceModes = SourceModes {
        inline: true,
        stored: true,
    };
    const STORED_ONLY: SourceModes = SourceModes {
        inline: false,
        stored: true,
    };

    #[test]
    fn stored_script_requires_exact_hash_and_retained_uuid() {
        let id = uuid::Uuid::new_v4().to_string();
        let req = json!({"job_id":id,"project_id":"alpha","program":"a.elf",
            "source":{"kind":"stored","script_name":"Check.java","source_sha256":"a".repeat(64)}});
        let (tool, args) = route(req.as_object().unwrap().clone(), BOTH_MODES).unwrap();
        assert_eq!(tool, STORED);
        assert_eq!(args["script_name"], "Check.java");
        let rejected = json!({"job_id":id,"project_id":"alpha","program":"a.elf",
            "source":{"kind":"inline","code":"System.out.println(1);"}});
        assert!(route(rejected.as_object().unwrap().clone(), STORED_ONLY).is_err());
    }
}
