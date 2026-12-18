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

pub fn supported(names: &[String]) -> (bool, bool) {
    (
        names.iter().any(|name| name == INLINE),
        names.iter().any(|name| name == STORED),
    )
}

pub fn public_name() -> &'static str {
    "start_managed_script_job"
}

pub fn tool(inline: bool, stored: bool) -> Tool {
    let mut kinds = Vec::new();
    if inline {
        kinds.push("inline");
    }
    if stored {
        kinds.push("stored");
    }
    let schema = json!({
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
    });
    Tool::new(
        public_name(),
        "Managed inline or exact-hash stored Java script job. Native Ghidra enforces script permissions; no dry-run or interrupt guarantee.",
        schema.as_object().unwrap().clone(),
    )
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

fn source(inline: bool, stored: bool, value: Value) -> Result<(String, Arguments), ErrorData> {
    let mut input = value.as_object().ok_or_else(reject)?.clone();
    let kind = required(&mut input, "kind", 8)?;
    let mut args = Arguments::new();
    let name = match kind.as_str() {
        Some("inline") if inline => {
            args.insert("code".into(), required(&mut input, "code", 256 * 1024)?);
            INLINE
        }
        Some("stored") if stored => {
            args.insert(
                "script_name".into(),
                required(&mut input, "script_name", 255)?,
            );
            let hash = required(&mut input, "source_sha256", 64)?;
            if !hash.as_str().is_some_and(|text| {
                text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
            }) {
                return Err(reject());
            }
            args.insert("source_sha256".into(), hash);
            STORED
        }
        _ => return Err(reject()),
    };
    if !input.is_empty() {
        return Err(reject());
    }
    Ok((name.into(), args))
}

/// The exact native job identity and script hash are forwarded without another runner.
pub fn route(
    mut input: Arguments,
    inline: bool,
    stored: bool,
) -> Result<(String, Arguments), ErrorData> {
    let spec = input.remove("source").ok_or_else(reject)?;
    let (native_name, mut args) = source(inline, stored, spec)?;
    for key in ["job_id", "project_id", "program"] {
        let value = required(&mut input, key, 512)?;
        if key == "job_id" && uuid::Uuid::parse_str(value.as_str().unwrap()).is_err() {
            return Err(reject());
        }
        args.insert(key.into(), value);
    }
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
    if !input.is_empty() {
        return Err(reject());
    }
    Ok((native_name, args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_script_requires_exact_hash_and_retained_uuid() {
        let id = uuid::Uuid::new_v4().to_string();
        let req = json!({"job_id":id,"project_id":"alpha","program":"a.elf",
            "source":{"kind":"stored","script_name":"Check.java","source_sha256":"a".repeat(64)}});
        let (tool, args) = route(req.as_object().unwrap().clone(), true, true).unwrap();
        assert_eq!(tool, STORED);
        assert_eq!(args["script_name"], "Check.java");
        let rejected = json!({"job_id":id,"project_id":"alpha","program":"a.elf",
            "source":{"kind":"inline","code":"System.out.println(1);"}});
        assert!(route(rejected.as_object().unwrap().clone(), false, true).is_err());
    }
}
