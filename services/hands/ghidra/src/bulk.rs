//! Composite semantic operations over reviewed, project-scoped native descriptors.
mod batch;
pub(crate) mod statistics;
#[cfg(test)]
mod tests;

mod single;
use crate::{
    catalog::{Catalog, Target},
    confidence,
    engine::{Arguments as Args, EngineError},
    mcp::Ghidra,
};
use rmcp::model::Tool;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) const STATS: &str = "/project_function_snapshot";
pub(crate) const BATCH: &str = "/batch_function_annotations";
pub(crate) const READ: &str = "/read_function_annotations";
pub(crate) const STATS_TOOL: &str = "project_statistics";
pub(crate) const BATCH_TOOL: &str = "batch_annotate_functions";
const DOCUMENTATION: &str = "get_function_documentation";
const APPLY: &str = "apply_function_documentation";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut digest = String::new();
    for byte in bytes {
        write!(digest, "{byte:02x}").unwrap();
    }
    digest
}

fn invalid(reason: &str) -> EngineError {
    EngineError::CallerRejected(reason.to_owned())
}
fn protocol() -> EngineError {
    EngineError::InvalidResponse
}

pub(crate) fn path_ok(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 512
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path[1..]
            .split('/')
            .all(|part| !matches!(part.trim(), "" | "." | ".."))
}

pub(crate) fn statistics_tool() -> Tool {
    let paths = json!({"type":"array","maxItems":4096,"items":{"type":"string","pattern":"^/"}});
    let schema = json!({"type":"object","additionalProperties":false,"required":["project_id"],
    "properties":{
        "project_id":{"type":"string","minLength":1},
        "tree":{"type":"string","default":"/","description":"Absolute project folder, recursive."},
        "paths":{"minItems":1,"description":"Exact absolute program paths within tree.",
            "type":"array","items":paths["items"],"maxItems":4096},
        "exclude_paths":paths,
        "reference_paths":paths,
        "deduplicate":{"type":"boolean","default":false,"description":"Keep the first path for each known executable SHA-256. Exclude superseded builds explicitly."}
    }});
    Tool::new(
        STATS_TOOL,
        "Native function totals and module confidence. Coverage is verified annotation count over non-entry, non-forwarder functions. Unavailable paths are separate. No session opens.",
        schema.as_object().unwrap().clone(),
    )
}

fn item_schema() -> Value {
    let mut item = Value::Object((*confidence::write_tool().input_schema).clone());
    for key in [
        "project_id",
        "program",
        "file_id",
        "revision",
        "session_generation",
    ] {
        item["properties"].as_object_mut().unwrap().remove(key);
        item["required"]
            .as_array_mut()
            .unwrap()
            .retain(|v| v != key);
    }
    item
}

pub(crate) fn batch_tool() -> Tool {
    let name = BATCH_TOOL;
    let item = item_schema();
    let schema = json!({"type":"object","additionalProperties":false,
        "required":["project_id","program","file_id","request_id","items"],"properties":{
            "project_id":{"type":"string","minLength":1},
            "program":{"type":"string","pattern":"^/","description":"Exact open program path."},
            "session_generation":{"type":"string","description":"Optional current project session from session_info."},
            "file_id":{"type":"string","minLength":1,"description":"From project_statistics for this exact path. Preserve across retries."},
            "request_id":{"type":"string","format":"uuid","description":"Unique per batch. Reuse only with identical input for reconciliation."},
            "items":{"type":"array","minItems":1,"maxItems":128,"items":item}}});
    Tool::new(
        name,
        "Apply checked evidence to one program and save once. Inspect per-item status and saved. After timeout repeat only with identical request_id and items.",
        schema.as_object().unwrap().clone(),
    )
}

struct Session<'a> {
    hand: &'a Ghidra,
    catalog: &'a Catalog,
    project: String,
    generation: String,
    passive: bool,
}

impl Session<'_> {
    async fn dispatch(&self, path: &str, args: Args) -> Result<Value, EngineError> {
        let target = match self.catalog.get(path) {
            Some(entry) => &entry.target,
            None => &Target::Native(self.catalog.private_annotation(path)?.clone()),
        };
        self.hand.require_project_available(target, &args)?;
        let Target::Native(native) = target else {
            return Err(protocol());
        };
        self.hand
            .native_call(native, args, Some(&self.generation), self.passive)
            .await
    }

    async fn call(&self, path: &str, mut args: Value, body: Value) -> Result<Value, EngineError> {
        args["project_id"] = json!(self.project);
        args["json_body"] = json!(body.to_string());
        self.dispatch(path, args.as_object().ok_or_else(protocol)?.clone())
            .await
    }
}

pub(crate) async fn editor_evidence(
    hand: &Ghidra,
    catalog: &Catalog,
    project: String,
    generation: String,
    args: Args,
) -> Result<Value, EngineError> {
    Session {
        hand,
        catalog,
        project,
        generation,
        passive: true,
    }
    .read_evidence(args)
    .await
}

pub(crate) async fn invoke(
    hand: &Ghidra,
    catalog: &Catalog,
    name: &str,
    mut args: Args,
) -> Result<Value, EngineError> {
    let project = args
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 512)
        .ok_or_else(|| invalid("Explicit project_id required"))?
        .to_owned();
    let generation = check_generation(hand, &project, name, &mut args)?;
    let session = Session {
        hand,
        catalog,
        project,
        generation,
        passive: false,
    };
    run_for_project(session, name, args).await
}

fn check_generation(
    hand: &Ghidra,
    project: &str,
    name: &str,
    args: &mut Args,
) -> Result<String, EngineError> {
    let generation = hand
        .projects
        .activity
        .generation(project)
        .ok_or_else(|| invalid("Project is not open"))?;
    if matches!(name, confidence::WRITE_ROUTE | BATCH_TOOL)
        && let Some(expected) = args.remove("session_generation")
        && expected != generation
    {
        return Err(invalid("Project session changed. Reload before editing."));
    }
    Ok(generation)
}

async fn run_for_project(
    session: Session<'_>,
    name: &str,
    mut args: Args,
) -> Result<Value, EngineError> {
    match name {
        confidence::READ_ROUTE => session.read_evidence(args).await,
        confidence::WRITE_ROUTE => session.write_evidence(args).await,
        STATS_TOOL | BATCH_TOOL => {
            args.remove("project_id");
            if name == STATS_TOOL {
                statistics::run(&session, args).await
            } else {
                batch::run(&session, args).await
            }
        }
        _ => Err(protocol()),
    }
}
