//! Independent typed read and write annotation contracts for native Ghidra.
//! Each mutation variant retains its original dry-run/clear and authorization semantics.
use crate::vocabulary::VocabularyMode;
use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

type Arguments = Map<String, Value>;
pub const READ_ROUTE: &str = "typed_read_comments";
pub const WRITE_ROUTE: &str = "typed_edit_comments";
const SOURCES: &[&str] = &[
    "get_comment",
    "batch_get_comments",
    "set_comment",
    "batch_set_comments",
    "clear_function_comments",
];

#[cfg(test)]
pub fn is_native_source(name: &str) -> bool {
    SOURCES.contains(&name)
}

pub fn any_source_present(names: &[String]) -> bool {
    SOURCES
        .iter()
        .any(|name| names.iter().any(|value| value == name))
}

pub fn source_ready(names: &[String]) -> bool {
    SOURCES
        .iter()
        .all(|name| names.iter().any(|value| value == name))
}

pub fn public_name(write: bool) -> &'static str {
    if write {
        "edit_annotations"
    } else {
        "query_annotations"
    }
}

pub fn tool(write: bool) -> Tool {
    let description = if write {
        "Write one comment, a native batch, or clear a function's comments with explicit mutation semantics."
    } else {
        "Read one comment or a bounded batch of comments in the exact program."
    };
    Tool::new(
        public_name(write),
        description,
        schema(write).as_object().unwrap().clone(),
    )
}

fn schema(write: bool) -> Value {
    let kind = if write {
        json!(["single", "batch", "clear"])
    } else {
        json!(["single", "batch"])
    };
    let mut props = json!({
        "kind":{"type":"string","enum":kind},
        "project_id":{"type":"string"}, "program":{"type":"string"},
        "address":{"type":"string"},
        "addresses":{"type":"array","items":{"type":"string"},"maxItems":100},
        "only_with_comments":{"type":"boolean"}
    });
    if write {
        add_write_schema_fields(&mut props);
    }
    json!({"type":"object", "additionalProperties":false,
        "required":["kind","project_id","program"], "properties":props})
}

fn add_write_schema_fields(props: &mut Value) {
    props["comment"] = json!({"type":"string","description":"The exact new comment; empty explicitly clears this kind"});
    props["type"] = json!({"type":"string","enum":["plate","pre","eol","post","repeatable"]});
    props["plate_comment"] = json!({"type":"string"});
    for field in ["dry_run", "clear_eol", "clear_plate", "clear_pre"] {
        props[field] = json!({"type":"boolean"});
    }
    props["decompiler_comments"] = json!({"type":"array"});
    props["disassembly_comments"] = json!({"type":"array"});
}

fn reject() -> ErrorData {
    ErrorData::invalid_params("Invalid typed comment operation; inspect help", None)
}

fn take_text(args: &mut Arguments, name: &str, max: usize) -> Result<Value, ErrorData> {
    let value = args.remove(name).ok_or_else(reject)?;
    if !value
        .as_str()
        .is_some_and(|text| !text.trim().is_empty() && text.len() <= max)
    {
        return Err(reject());
    }
    Ok(value)
}

fn base(args: &mut Arguments) -> Result<Arguments, ErrorData> {
    let mut native = Arguments::new();
    for key in ["project_id", "program"] {
        native.insert(key.into(), take_text(args, key, 512)?);
    }
    Ok(native)
}

fn batch_addresses(args: &mut Arguments) -> Result<Value, ErrorData> {
    let source = args.remove("addresses").ok_or_else(reject)?;
    let addresses = source.as_array().ok_or_else(reject)?;
    if addresses.is_empty() || addresses.len() > 100 {
        return Err(reject());
    }
    let mut values = Vec::new();
    for address in addresses {
        let address = address.as_str().ok_or_else(reject)?;
        if address.trim().is_empty() || address.len() > 128 || address.contains(',') {
            return Err(reject());
        }
        values.push(address);
    }
    Ok(json!(values.join(",")))
}

fn read_variant(
    args: &mut Arguments,
    native: &mut Arguments,
    kind: &str,
) -> Result<&'static str, ErrorData> {
    match kind {
        "single" => {
            native.insert("address".into(), take_text(args, "address", 128)?);
            Ok("get_comment")
        }
        "batch" => {
            native.insert("addresses".into(), batch_addresses(args)?);
            if let Some(filter) = args.remove("only_with_comments") {
                if !filter.is_boolean() {
                    return Err(reject());
                }
                native.insert("only_with_comments".into(), filter);
            }
            Ok("batch_get_comments")
        }
        _ => Err(reject()),
    }
}

fn optional_fields(
    args: &mut Arguments,
    native: &mut Arguments,
    fields: &[&str],
) -> Result<(), ErrorData> {
    for name in fields {
        if let Some(value) = args.remove(*name) {
            if !value.is_boolean() {
                return Err(reject());
            }
            native.insert((*name).into(), value);
        }
    }
    Ok(())
}

fn write_single(args: &mut Arguments, native: &mut Arguments) -> Result<&'static str, ErrorData> {
    native.insert("address".into(), take_text(args, "address", 128)?);
    let comment = args.remove("comment").ok_or_else(reject)?;
    if comment.as_str().is_none_or(|text| text.len() > 65536) {
        return Err(reject());
    }
    native.insert("comment".into(), comment);
    if let Some(kind) = args.remove("type") {
        let allowed = ["plate", "pre", "eol", "post", "repeatable"];
        if !kind.as_str().is_some_and(|text| allowed.contains(&text)) {
            return Err(reject());
        }
        native.insert("type".into(), kind);
    }
    optional_fields(args, native, &["dry_run"])?;
    Ok("set_comment")
}

fn valid_batch_field(name: &str, value: &Value) -> bool {
    match name {
        "plate_comment" => value.as_str().is_some_and(|text| text.len() <= 65536),
        _ => value.is_array() && value.as_array().is_some_and(|rows| rows.len() <= 100),
    }
}

fn write_batch(args: &mut Arguments, native: &mut Arguments) -> Result<&'static str, ErrorData> {
    native.insert("address".into(), take_text(args, "address", 128)?);
    for name in [
        "plate_comment",
        "decompiler_comments",
        "disassembly_comments",
    ] {
        if let Some(value) = args.remove(name) {
            if !valid_batch_field(name, &value) {
                return Err(reject());
            }
            native.insert(name.into(), value);
        }
    }
    optional_fields(args, native, &["dry_run"])?;
    Ok("batch_set_comments")
}

fn write_clear(args: &mut Arguments, native: &mut Arguments) -> Result<&'static str, ErrorData> {
    native.insert("address".into(), take_text(args, "address", 128)?);
    optional_fields(args, native, &["clear_eol", "clear_plate", "clear_pre"])?;
    Ok("clear_function_comments")
}

pub fn route(
    _mode: VocabularyMode,
    write: bool,
    mut args: Arguments,
) -> Result<(String, Arguments), ErrorData> {
    let kind = args
        .remove("kind")
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(reject)?;
    let mut native = base(&mut args)?;
    let method = match (write, kind.as_str()) {
        (false, _) => read_variant(&mut args, &mut native, &kind)?,
        (true, "single") => write_single(&mut args, &mut native)?,
        (true, "batch") => write_batch(&mut args, &mut native)?,
        (true, "clear") => write_clear(&mut args, &mut native)?,
        _ => return Err(reject()),
    };
    if !args.is_empty() {
        return Err(reject());
    }
    Ok((method.into(), native))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route_fixture(write: bool, input: &Value) -> Result<(String, Arguments), ErrorData> {
        route(
            VocabularyMode::Command,
            write,
            input.as_object().unwrap().clone(),
        )
    }

    #[test]
    fn annotation_mutations_retain_exact_native_dry_run_and_clear_distinctions() {
        let read = json!({"kind":"batch","project_id":"p","program":"a.elf",
            "addresses":["code:1000","data:400"],"only_with_comments":true});
        let (name, native) = route_fixture(false, &read).unwrap();
        assert_eq!(name, "batch_get_comments");
        assert_eq!(native["addresses"], "code:1000,data:400");
        let clear = json!({"kind":"clear","project_id":"p","program":"a.elf",
            "address":"code:1000","dry_run":true});
        assert!(route_fixture(true, &clear).is_err());
    }
}
