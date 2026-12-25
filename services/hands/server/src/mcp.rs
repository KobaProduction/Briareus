//! Native wire boundary, using the catalog captured from the legacy Server.
use crate::rejection::{RequestRejected, require_request};
use crate::{
    cache_ownership,
    ingress::{self, IngestRequest},
    jobs::{Jobs, StartRequest},
    process::ExecRequest,
    terminal::{GitGuidance, OwnerPolicyReader},
    workspace::{
        ChunkWrite, FileError, FileWriteOptions, TransferKind, TransferOptions, Workspace,
    },
};
use anyhow::Result;
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use briareus_hand_core::{DiagnosticPolicy, HandError, Telemetry, ToolOutcome};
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
const INSTRUCTIONS: &str = "Call get_help({}) before opening or creating a Server project; it returns the bundled workflow. Inspect existing workspaces, remotes, Git state, branches and worktrees first. Reuse /workspace/projects/<repo>; never create dated/task-suffixed clones.";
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
    fn validate_fields(
        schema: &serde_json::Map<String, Value>,
        fields: &serde_json::Map<String, Value>,
    ) -> Result<()> {
        require_request!(
            fields.keys().all(|key| schema.contains_key(key)),
            "unexpected tool argument"
        );
        Ok(())
    }

    fn require_fields(
        fields: &serde_json::Map<String, Value>,
        required: Option<&Vec<Value>>,
    ) -> Result<()> {
        if let Some(required) = required {
            for key in required {
                let key = key.as_str().unwrap_or("");
                require_request!(fields.contains_key(key), "missing required argument {key}");
            }
        }
        Ok(())
    }

    fn defaults(
        schema: &serde_json::Map<String, Value>,
        fields: &mut serde_json::Map<String, Value>,
    ) {
        for (key, property) in schema {
            if let Some(default) = property.get("default") {
                fields.entry(key).or_insert_with(|| default.clone());
            }
        }
    }

    fn new(name: &str, mut value: Value) -> Result<Self> {
        let tool = schema(name).ok_or_else(|| RequestRejected("unknown Server tool".into()))?;
        let schema = tool.input_schema.as_ref();
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow::anyhow!("invalid tool schema"))?;
        let fields = value
            .as_object_mut()
            .ok_or_else(|| RequestRejected("tool arguments must be an object".into()))?;
        Self::validate_fields(properties, fields)?;
        Self::require_fields(fields, schema.get("required").and_then(Value::as_array))?;
        Self::defaults(properties, fields);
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
    pub policy: OwnerPolicyReader,
    pub guidance: GitGuidance,
    pub telemetry: Telemetry,
    pub version: String,
    pub user_guidance: Option<(GuidanceRepository, Authority)>,
}
impl Hand {
    async fn terminal_exec(&self, args: Args) -> Result<Value> {
        let request = args.decode::<ExecRequest>()?;
        let policy = self.policy.current().await?;
        let output = self.jobs.runtime().exec(request, policy).await?;
        Ok(self.guidance.annotate(output).await)
    }

    async fn start_job(&self, args: Args) -> Result<Value> {
        let request = args.decode::<StartRequest>()?;
        self.jobs.start(request, self.policy.current().await?).await
    }

    async fn read_job(&self, args: Args) -> Result<Value> {
        let result = self
            .jobs
            .read(
                &args.get::<String>("job_id")?,
                args.get("cursor")?,
                args.get("max_bytes")?,
                args.get("wait_seconds")?,
            )
            .await?;
        Ok(self.guidance.annotate(result).await)
    }

    async fn ingest_file(&self, args: Args) -> Result<Value> {
        let runtime = self.jobs.runtime();
        Ok(ingress::ingest(
            &runtime.workspace,
            args.decode::<IngestRequest>()?,
            runtime.settings.upload_max_bytes,
        )
        .await?)
    }

    async fn background_dispatch(&self, name: &str, args: Args) -> Result<Value> {
        let operation = name.to_owned();
        let jobs = self.jobs.clone();
        tokio::task::spawn_blocking(move || Self::sync_dispatch(&jobs, &operation, args)).await?
    }

    async fn job_control(&self, name: &str, args: Args) -> Result<Value> {
        match name {
            "job_wait" => {
                self.jobs
                    .wait(&args.get::<String>("job_id")?, args.get("timeout_seconds")?)
                    .await
            }
            "job_cancel" => {
                self.jobs
                    .cancel(&args.get::<String>("job_id")?, args.get("grace_seconds")?)
                    .await
            }
            "workspace_delete" => {
                self.jobs
                    .workspace_delete(&args.get::<String>("workspace_id")?, args.get("force")?)
                    .await
            }
            _ => Err(RequestRejected("unknown Server tool".into()).into()),
        }
    }

    pub async fn dispatch(&self, name: &str, value: Value) -> Result<Value> {
        let args = Args::new(name, value)?;
        match name {
            "terminal_exec" => self.terminal_exec(args).await,
            "job_start" => self.start_job(args).await,
            "job_read" => self.read_job(args).await,
            "job_wait" | "job_cancel" | "workspace_delete" => self.job_control(name, args).await,
            "file_ingest" => self.ingest_file(args).await,
            _ => self.background_dispatch(name, args).await,
        }
    }
    fn cache_dispatch(jobs: &Jobs, name: &str, args: Args) -> Result<Value> {
        let settings = &jobs.runtime().settings;
        let root = settings
            .cache_root
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("managed Server cache unavailable"))?;
        let projects = settings.workspace_root.join("projects");
        match name {
            "build_cache_status" => cache_ownership::inventory(root, &projects),
            "build_cache_prune" => Ok(serde_json::to_value(cache_ownership::prune(
                root,
                &projects,
                settings.build_cache_retention,
                args.get("apply")?,
            )?)?),
            _ => Err(RequestRejected("unknown Server tool".into()).into()),
        }
    }

    fn file_reads(jobs: &Jobs, name: &str, args: Args) -> Result<Value> {
        let workspace = &jobs.runtime().workspace;
        match name {
            "file_status" => workspace.status(),
            "file_list" => workspace.list(
                &args.get::<String>("path")?,
                args.get("offset")?,
                args.get("limit")?,
            ),
            "file_info" => workspace.info(&args.get::<String>("path")?),
            "file_read" => workspace.read(
                &args.get::<String>("path")?,
                args.get("offset")?,
                args.get("length")?,
            ),
            "file_hash" => workspace.hash(&args.get::<String>("path")?),
            _ => return Err(RequestRejected("unknown Server tool".into()).into()),
        }
        .map_err(Into::into)
    }

    fn write_text_file(workspace: &Workspace, args: Args) -> Result<Value> {
        let create_parents = args.get("create_parents")?;
        let options = if args.get("overwrite")? {
            FileWriteOptions::replace(create_parents)
        } else {
            FileWriteOptions::create_new(create_parents)
        };
        Ok(workspace.write_text(
            &args.get::<String>("path")?,
            &args.get::<String>("content")?,
            options,
        )?)
    }

    fn write_chunk_file(jobs: &Jobs, args: Args) -> Result<Value> {
        let path: String = args.get("path")?;
        let data: String = args.get("data_base64")?;
        let request = ChunkWrite {
            path: &path,
            data_base64: &data,
            offset: args.get("offset")?,
            disposition: args.get::<bool>("truncate")?.into(),
            create_parents: args.get("create_parents")?,
            max_bytes: jobs.runtime().settings.upload_max_bytes,
        };
        Ok(jobs.runtime().workspace.write_chunk(request)?)
    }

    fn file_writes(jobs: &Jobs, name: &str, args: Args) -> Result<Value> {
        match name {
            "file_write_text" => Self::write_text_file(&jobs.runtime().workspace, args),
            "file_write" => Self::write_chunk_file(jobs, args),
            _ => Self::file_mutations(jobs, name, args),
        }
    }

    fn transfer_file(workspace: &Workspace, args: Args, kind: TransferKind) -> Result<Value> {
        let options = TransferOptions {
            kind,
            overwrite: args.get("overwrite")?,
        };
        Ok(workspace.transfer(
            &args.get::<String>("source")?,
            &args.get::<String>("destination")?,
            options,
        )?)
    }

    fn file_mutations(jobs: &Jobs, name: &str, args: Args) -> Result<Value> {
        let workspace = &jobs.runtime().workspace;
        Ok(match name {
            "file_mkdir" => workspace.mkdir(&args.get::<String>("path")?, args.get("parents")?)?,
            "file_copy" => return Self::transfer_file(workspace, args, TransferKind::Copy),
            "file_move" => return Self::transfer_file(workspace, args, TransferKind::Move),
            "file_delete" => {
                workspace.delete(&args.get::<String>("path")?, args.get("recursive")?)?
            }
            _ => return Err(RequestRejected("unknown Server tool".into()).into()),
        })
    }

    fn workspace_dispatch(jobs: &Jobs, name: &str, args: Args) -> Result<Value> {
        Ok(match name {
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
            _ => return Self::job_mutations(jobs, name, args),
        })
    }

    fn job_mutations(jobs: &Jobs, name: &str, args: Args) -> Result<Value> {
        Ok(match name {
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

    fn sync_dispatch(jobs: &Jobs, name: &str, args: Args) -> Result<Value> {
        match name {
            "read_project_workflow" => Ok(json!({"result":SKILL})),
            "build_cache_status" | "build_cache_prune" => Self::cache_dispatch(jobs, name, args),
            "file_status" | "file_list" | "file_info" | "file_read" | "file_hash" => {
                Self::file_reads(jobs, name, args)
            }
            "file_write_text" | "file_write" => Self::file_writes(jobs, name, args),
            "file_mkdir" | "file_copy" | "file_move" | "file_delete" => {
                Self::file_mutations(jobs, name, args)
            }
            _ => Self::workspace_dispatch(jobs, name, args),
        }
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
impl Hand {
    fn record_tool_result(&self, name: &str, started: Instant, result: &Result<Value>) {
        let safe_name = schema(name).map_or("unknown_tool", |_| name);
        let outcome = result.as_ref().map(|_| ()).map_err(classify_error);
        self.telemetry.record_outcome_with_policy(
            ToolOutcome::new("server", safe_name, started, outcome.as_ref().map(|_| ())),
            DiagnosticPolicy::All,
        );
    }

    fn result_content(name: &str, value: &Value) -> String {
        if name == "read_project_workflow" {
            SKILL.to_owned()
        } else {
            value.to_string()
        }
    }

    fn tool_reply(name: &str, result: Result<Value>) -> CallToolResponse {
        let mut reply = match result {
            Ok(value) => {
                let content = Self::result_content(name, &value);
                let mut reply = CallToolResult::success(vec![ContentBlock::text(content)]);
                reply.structured_content = Some(value);
                reply
            }
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        };
        reply.result_type = Some(ResultType::COMPLETE);
        CallToolResponse::Complete(reply)
    }
}

async fn dispatch_server_tool(
    hand: &Hand,
    request: CallToolRequestParams,
) -> std::result::Result<CallToolResponse, ErrorData> {
    let started = Instant::now();
    let name = request.name.to_string();
    let invalid = request.input_responses.is_some() || request.request_state.is_some();
    let arguments = Value::Object(request.arguments.unwrap_or_default());
    let result = if invalid {
        Err(RequestRejected("invalid tool request".into()).into())
    } else {
        hand.dispatch(&name, arguments).await
    };
    hand.record_tool_result(&name, started, &result);
    Ok(Hand::tool_reply(&name, result))
}

async fn server_help(
    hand: &Hand,
    args: serde_json::Map<String, Value>,
    context: &RequestContext<RoleServer>,
) -> std::result::Result<Value, ErrorData> {
    let response = unified_help::resolve_with_user(
        unified_help::Guide {
            uri: SKILL_URI,
            markdown: SKILL,
        },
        args,
        context,
        hand.user_guidance
            .as_ref()
            .map(|(repo, authority)| (repo, authority)),
        catalog(),
    )
    .await?;
    Ok(response)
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
        Ok(ListToolsResult::with_all_items(
            catalog()
                .iter()
                .cloned()
                .chain(std::iter::once(unified_help::tool()))
                .collect(),
        ))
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
        if request.name.as_ref() == unified_help::TOOL {
            let response =
                server_help(self, request.arguments.unwrap_or_default(), &context).await?;
            return Ok(CallToolResponse::Complete(CallToolResult::structured(
                response,
            )));
        }

        let tool = request.name.to_string();
        let arguments = request.arguments.clone().unwrap_or_default();
        let mut response = dispatch_server_tool(self, request).await?;
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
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
