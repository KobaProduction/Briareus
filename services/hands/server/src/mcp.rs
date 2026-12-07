//! Native wire boundary, using the catalog captured from the legacy Server.
use crate::rejection::{RequestRejected, require_request};
use crate::{
    ingress::{self, IngestRequest},
    jobs::{Jobs, StartRequest},
    process::ExecRequest,
    terminal::{GitGuidance, PolicyClient},
    workspace::FileError,
};
use anyhow::Result;
use briareus_hand_core::{AuditMetadata, AuditReporter, HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{sync::OnceLock, time::Instant};

const SKILL: &str = include_str!("skills/server-project-workflow/SKILL.md");
const SKILL_URI: &str = "skill://server-project-workflow/SKILL.md";
const MANIFEST_URI: &str = "skill://server-project-workflow/_manifest";
const PROMPT_DESCRIPTION: &str =
    "Load the locally packaged Briareus workflow, independent of external Git.";
const INSTRUCTIONS: &str = "Use skill://server-project-workflow/SKILL.md before opening or creating a Server project. Inspect existing workspaces, remotes, Git state, branches and worktrees first. Reuse /workspace/projects/<repo>; never create dated/task-suffixed clones.";
fn typed<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("static Server wire contract")
}
pub fn catalog() -> &'static [Tool] {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        serde_json::from_str(include_str!("tools.json")).expect("captured Server tool catalog")
    })
}
fn schema(name: &str) -> Option<&'static Tool> {
    catalog().iter().find(|t| t.name.as_ref() == name)
}
fn classify_error(error: &anyhow::Error) -> HandError {
    if error.downcast_ref::<RequestRejected>().is_some()
        || matches!(
            error.downcast_ref::<FileError>(),
            Some(FileError::Invalid(_))
        )
        || matches!(
            error.downcast_ref::<ingress::IngressError>(),
            Some(
                ingress::IngressError::Invalid(_)
                    | ingress::IngressError::File(FileError::Invalid(_))
            )
        )
    {
        HandError::Invalid("Server caller rejected".into())
    } else {
        HandError::Runtime("Server operation failed")
    }
}

struct Args(Value);
impl Args {
    fn new(name: &str, mut value: Value) -> Result<Self> {
        let tool = schema(name).ok_or_else(|| RequestRejected("unknown Server tool".into()))?;
        let schema = tool.input_schema.as_ref();
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow::anyhow!("invalid tool schema"))?;
        let args = value
            .as_object_mut()
            .ok_or_else(|| RequestRejected("tool arguments must be an object".into()))?;
        require_request!(
            args.keys().all(|key| properties.contains_key(key)),
            "unexpected tool argument"
        );
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for key in required {
                let key = key.as_str().unwrap_or("");
                require_request!(args.contains_key(key), "missing required argument {key}");
            }
        }
        for (key, property) in properties {
            if let Some(default) = property.get("default") {
                args.entry(key).or_insert_with(|| default.clone());
            }
        }
        Ok(Self(value))
    }
    fn get<T: DeserializeOwned>(&self, key: &str) -> Result<T> {
        serde_json::from_value(self.0[key].clone())
            .map_err(|_| RequestRejected(format!("invalid argument {key}")).into())
    }
    fn decode<T: DeserializeOwned>(self) -> Result<T> {
        serde_json::from_value(self.0)
            .map_err(|_| RequestRejected("invalid tool arguments".into()).into())
    }
}
#[derive(Clone)]
pub struct Hand {
    pub jobs: Jobs,
    pub policy: PolicyClient,
    pub guidance: GitGuidance,
    pub audit: AuditReporter,
    pub telemetry: Telemetry,
    pub version: String,
}
impl Hand {
    pub async fn dispatch(&self, name: &str, value: Value) -> Result<Value> {
        let args = Args::new(name, value)?;
        let jobs = &self.jobs;
        match name {
            "terminal_exec" => Ok(self
                .guidance
                .annotate(
                    jobs.runtime()
                        .exec(args.decode::<ExecRequest>()?, self.policy.current().await)
                        .await?,
                )
                .await),
            "job_start" => {
                jobs.start(args.decode::<StartRequest>()?, self.policy.current().await)
                    .await
            }
            "job_read" => Ok(self
                .guidance
                .annotate(
                    jobs.read(
                        &args.get::<String>("job_id")?,
                        args.get("cursor")?,
                        args.get("max_bytes")?,
                        args.get("wait_seconds")?,
                    )
                    .await?,
                )
                .await),
            "job_wait" => {
                jobs.wait(&args.get::<String>("job_id")?, args.get("timeout_seconds")?)
                    .await
            }
            "job_cancel" => {
                jobs.cancel(&args.get::<String>("job_id")?, args.get("grace_seconds")?)
                    .await
            }
            "workspace_delete" => {
                jobs.workspace_delete(&args.get::<String>("workspace_id")?, args.get("force")?)
                    .await
            }
            "file_ingest" => Ok(ingress::ingest(
                &jobs.runtime().workspace,
                args.decode::<IngestRequest>()?,
                jobs.runtime().settings.upload_max_bytes,
            )
            .await?),
            _ => {
                let name = name.to_owned();
                let jobs = jobs.clone();
                tokio::task::spawn_blocking(move || Self::sync_dispatch(&jobs, &name, args)).await?
            }
        }
    }
    fn sync_dispatch(jobs: &Jobs, name: &str, args: Args) -> Result<Value> {
        let w = &jobs.runtime().workspace;
        Ok(match name {
            "read_project_workflow" => json!({"result":SKILL}),
            "file_status" => w.status()?,
            "file_list" => w.list(
                &args.get::<String>("path")?,
                args.get("offset")?,
                args.get("limit")?,
            )?,
            "file_info" => w.info(&args.get::<String>("path")?)?,
            "file_read" => w.read(
                &args.get::<String>("path")?,
                args.get("offset")?,
                args.get("length")?,
            )?,
            "file_hash" => w.hash(&args.get::<String>("path")?)?,
            "file_write_text" => w.write_text(
                &args.get::<String>("path")?,
                &args.get::<String>("content")?,
                args.get("overwrite")?,
                args.get("create_parents")?,
            )?,
            "file_write" => w.write_chunk(
                &args.get::<String>("path")?,
                &args.get::<String>("data_base64")?,
                args.get("offset")?,
                args.get("truncate")?,
                args.get("create_parents")?,
                jobs.runtime().settings.upload_max_bytes,
            )?,
            "file_mkdir" => w.mkdir(&args.get::<String>("path")?, args.get("parents")?)?,
            "file_copy" | "file_move" => w.transfer(
                &args.get::<String>("source")?,
                &args.get::<String>("destination")?,
                args.get("overwrite")?,
                name == "file_move",
            )?,
            "file_delete" => w.delete(&args.get::<String>("path")?, args.get("recursive")?)?,
            "terminal_status" => jobs.terminal_status()?,
            "workspace_list" => jobs.workspace_list()?,
            "workspace_create" => jobs.workspace_create(&args.get::<String>("workspace_id")?)?,
            "workspace_info" => jobs.workspace_info(&args.get::<String>("workspace_id")?)?,
            "job_status" => jobs.status(&args.get::<String>("job_id")?)?,
            "job_list" => jobs.list(
                &args.get::<String>("workspace_id")?,
                &args.get::<String>("state")?,
                args.get("offset")?,
                args.get("limit")?,
            )?,
            "job_delete" => jobs.delete(&args.get::<String>("job_id")?, "explicit_job_delete")?,
            "job_cleanup" => jobs.cleanup(
                args.get("older_than_hours")?,
                args.get("dry_run")?,
                args.get("limit")?,
            )?,
            "job_write" => {
                jobs.write(&args.get::<String>("job_id")?, &args.get::<String>("data")?)?
            }
            "job_resize" => jobs.resize(
                &args.get::<String>("job_id")?,
                args.get("cols")?,
                args.get("rows")?,
            )?,
            _ => return Err(RequestRejected("unknown Server tool".into()).into()),
        })
    }
}
fn resource(name: &str, uri: &str, description: &str, mime: &str, manifest: bool) -> Resource {
    typed(
        json!({"name":name,"uri":uri,"description":description,"mimeType":mime,"_meta":{"fastmcp":{"tags":[],"skill":{"name":"server-project-workflow","is_manifest":manifest}}}}),
    )
}
fn skill() -> Skill {
    Skill::new(
        SKILL_URI,
        SkillFrontmatter::new(
            "server-project-workflow",
            "Use Briareus Server to open, clone, build, or modify project sources without duplicate repository folders or lost work.",
        ),
        SkillResources::Files(vec![SkillResource::from_bytes(SKILL_URI, SKILL.as_bytes())]),
    )
}
// Preserve useful operational metadata, not arbitrary terminal/file content.
// The old Python command-prefix audit could contain caller-supplied secrets.
fn audit_fields(tool: &str, value: &Value, arguments: bool) -> Value {
    let mut fields = serde_json::Map::new();
    let file = tool.starts_with("file_");
    let terminal =
        tool.starts_with("terminal_") || tool.starts_with("workspace_") || tool.starts_with("job_");
    if !file && !terminal {
        return json!({"detail":"workflow content omitted"});
    }
    if !arguments && terminal {
        return json!({"detail":"terminal result omitted from Management audit"});
    }
    if let Some(obj) = value.as_object() {
        for (key, value) in obj {
            let selected = match key.as_str() {
                "workspace_id" if arguments => value
                    .as_str()
                    .filter(|s| crate::workspace::project_identifier(s).is_ok())
                    .map(|s| json!(s)),
                "job_id" if arguments => value
                    .as_str()
                    .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(|s| json!(s)),
                "path" | "source" | "destination" if file => value
                    .as_str()
                    .filter(|s| {
                        s.len() <= 1024
                            && !s.is_empty()
                            && s.bytes().all(|b| {
                                b.is_ascii_alphanumeric()
                                    || matches!(b, b'/' | b'.' | b'_' | b'-' | b' ')
                            })
                    })
                    .map(|s| json!(s)),
                "name" | "type" | "mime_type" if file && !arguments => value
                    .as_str()
                    .filter(|s| {
                        s.len() <= 256
                            && s.bytes().all(|b| {
                                b.is_ascii_alphanumeric()
                                    || matches!(b, b'/' | b'.' | b'_' | b'-' | b' ' | b'+')
                            })
                    })
                    .map(|s| json!(s)),
                "offset" | "length" | "limit" | "size_bytes" | "bytes_read" | "bytes_written"
                | "next_offset" | "modified_at_ns" | "count" | "total" | "cursor" | "max_bytes"
                | "max_output_bytes" | "timeout_seconds" | "wait_seconds" | "grace_seconds"
                | "cols" | "rows" | "older_than_hours" | "expected_size" | "free_bytes"
                | "used_bytes" | "total_bytes"
                    if value.is_number() =>
                {
                    Some(value.clone())
                }
                "overwrite" | "truncate" | "create_parents" | "parents" | "recursive" | "force"
                | "interactive" | "dry_run" | "eof" | "truncated" | "deleted"
                | "already_absent" | "completed"
                    if value.is_boolean() =>
                {
                    Some(value.clone())
                }
                "command" | "data" | "content" | "data_base64" if arguments => {
                    if let Some(s) = value.as_str() {
                        fields.insert(format!("{key}_chars"), json!(s.chars().count()));
                    }
                    None
                }
                _ => None,
            };
            if let Some(selected) = selected {
                fields.insert(key.clone(), selected);
            }
        }
    }
    if fields.is_empty() {
        fields.insert("detail".into(), json!("non-metadata content omitted"));
    }
    Value::Object(fields)
}
impl ServerHandler for Hand {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .enable_skills()
                .build(),
        )
        .with_server_info(Implementation::new("server", self.version.clone()))
        .with_instructions(INSTRUCTIONS)
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(catalog().to_vec()))
    }
    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(vec![
            resource(
                "server-project-workflow/SKILL.md",
                SKILL_URI,
                "Skill: server-project-workflow",
                "text/markdown",
                false,
            ),
            resource(
                "server-project-workflow/_manifest",
                MANIFEST_URI,
                "File listing for server-project-workflow",
                "application/json",
                true,
            ),
        ]))
    }
    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![typed(
            json!({"name":"server-project-workflow_files","uriTemplate":"skill://server-project-workflow/{path*}","description":"Access files within server-project-workflow","mimeType":"application/octet-stream","_meta":{"fastmcp":{"tags":[]}}}),
        )]))
    }
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceResponse, ErrorData> {
        let (mime,body)=match request.uri.as_str(){
            SKILL_URI=>("text/markdown",SKILL.to_owned()),
            MANIFEST_URI=>("application/json",serde_json::to_string_pretty(&json!({"skill":"server-project-workflow","files":[{"path":"SKILL.md","size":SKILL.len(),"hash":sha256_digest(SKILL.as_bytes())}]})).expect("manifest")),
            _=>return Err(ErrorData::resource_not_found("unknown workflow resource",None)),
        };
        Ok(ReadResourceResult::new(vec![typed(
            json!({"uri":request.uri,"mimeType":mime,"text":body}),
        )])
        .into())
    }
    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(vec![typed(
            json!({"name":"project_workflow","title":"Briareus Hand workflow","description":PROMPT_DESCRIPTION,"arguments":[],"_meta":{"fastmcp":{"tags":[]}}}),
        )]))
    }
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<GetPromptResponse, ErrorData> {
        if request.name != "project_workflow"
            || request.arguments.as_ref().is_some_and(|v| !v.is_empty())
        {
            return Err(ErrorData::invalid_params(
                "unknown workflow prompt or unexpected arguments",
                None,
            ));
        }
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, SKILL)])
                .with_description(PROMPT_DESCRIPTION)
                .into(),
        )
    }
    async fn list_skills(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListSkillsResult, ErrorData> {
        Ok(typed(json!({"skills":[skill()]})))
    }
    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<GetSkillResult, ErrorData> {
        if request.uri != SKILL_URI {
            return Err(ErrorData::invalid_params("unknown workflow skill", None));
        }
        Ok(typed(json!({"skill":skill()})))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = request.name.to_string();
        let safe = if schema(&name).is_some() {
            name.as_str()
        } else {
            "unknown_tool"
        };
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let metadata = audit_fields(safe, &arguments, true);
        let request_id = match context.id {
            NumberOrString::Number(id) => Some(id),
            _ => None,
        };
        let result = if request.input_responses.is_some() || request.request_state.is_some() {
            Err(RequestRejected("invalid tool request".into()).into())
        } else {
            self.dispatch(&name, arguments).await
        };
        let outcome = result.as_ref().map(|_| ()).map_err(classify_error);
        let summary = result
            .as_ref()
            .map(|value| audit_fields(safe, value, false))
            .unwrap_or(Value::Null);
        self.audit.record_outcome_with_metadata(
            "server",
            safe,
            "",
            started,
            &outcome,
            AuditMetadata::from_safe_fields(request_id, metadata, summary),
        );
        self.telemetry.record_outcome_with_rejection_warning(
            "server",
            safe,
            started,
            outcome.as_ref().map(|_| ()),
            true,
        );
        let mut reply = match result {
            Ok(value) => {
                let content = if name == "read_project_workflow" {
                    SKILL.to_owned()
                } else {
                    value.to_string()
                };
                let mut reply = CallToolResult::success(vec![ContentBlock::text(content)]);
                reply.structured_content = Some(value);
                reply
            }
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        };
        reply.result_type = Some(ResultType::COMPLETE);
        Ok(CallToolResponse::Complete(reply))
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::*;
    #[test]
    fn only_typed_server_rejections_are_warning() {
        assert!(classify_error(&RequestRejected("bad input".into()).into()).is_caller_rejection());
        assert!(
            classify_error(&FileError::Invalid("bad path".into()).into()).is_caller_rejection()
        );
        assert!(!classify_error(&anyhow::anyhow!("registry unavailable")).is_caller_rejection());
        assert!(
            !classify_error(
                &ingress::IngressError::File(FileError::Io(std::io::ErrorKind::Other)).into()
            )
            .is_caller_rejection()
        );
    }
}
