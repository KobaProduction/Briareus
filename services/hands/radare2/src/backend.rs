//! Own exactly one native r2mcp worker and its selected-file context.
use anyhow::{Context, ensure};
use rmcp::{
    ErrorData,
    model::{CallToolRequestParams, CallToolResult, ContentBlock, MetaObject, Tool},
};
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    time::timeout,
};

const CATALOG_TIMEOUT: Duration = Duration::from_secs(60);
const CALL_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_FRAME: usize = 16 * 1024 * 1024;
const MAX_TOOLS: usize = 1024;
const HANDOFF_CODE: i64 = -32071;
const HANDOFF_MESSAGE: &str = "Verified checkpoint handoff; open not executed";
pub const OPEN_FILE_REQUIRED: &str = "Use the open_file method before calling any other method";

#[derive(Clone)]
pub struct EngineConfig {
    program: PathBuf,
    workspace: PathBuf,
    checkpoint: Option<PathBuf>,
    call_timeout: Duration,
}

impl EngineConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let workspace = PathBuf::from(
            std::env::var("SERVER_MOUNT_PATH").unwrap_or_else(|_| "/workspace".into()),
        );
        ensure!(
            workspace.is_absolute(),
            "SERVER_MOUNT_PATH must be absolute"
        );
        let workspace = workspace
            .canonicalize()
            .context("Native workspace unavailable")?;
        ensure!(workspace.is_dir(), "Native workspace unavailable");
        let checkpoint = std::env::var_os("BRIAREUS_RADARE2_STATE_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .map(|path| -> anyhow::Result<PathBuf> {
                ensure!(
                    path.is_absolute(),
                    "Native state directory must be absolute"
                );
                let info = path
                    .symlink_metadata()
                    .context("Native state directory unavailable")?;
                // Read effective uid without trusting a caller-supplied identity.
                let uid = unsafe { libc::geteuid() };
                ensure!(
                    info.is_dir()
                        && !info.file_type().is_symlink()
                        && info.uid() == uid
                        && info.mode() & 0o777 == 0o700,
                    "Native state directory must be private"
                );
                Ok(path)
            })
            .transpose()?;
        Ok(Self {
            program: "/usr/local/bin/r2mcp".into(),
            workspace,
            checkpoint,
            call_timeout: CALL_TIMEOUT,
        })
    }

    #[cfg(feature = "test-fixture")]
    pub fn fixture(
        program: PathBuf,
        workspace: PathBuf,
        checkpoint: Option<PathBuf>,
        call_timeout: Duration,
    ) -> Self {
        Self {
            program,
            workspace,
            checkpoint,
            call_timeout,
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        // Keep only engine-owned variables; never forward Panel/OTLP credentials.
        cmd.env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", "/home/briareus")
            .env("R2_NOPLUGINS", "0")
            .current_dir(&self.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(state) = &self.checkpoint {
            cmd.env("R2MCP_CHECKPOINT_DIR", state)
                .arg("-s")
                .arg(&self.workspace);
        }
        cmd
    }
}

#[derive(Debug)]
pub enum Failure {
    Unavailable,
    Protocol { code: i64, message: String },
    UnknownTool,
    Selection,
}

impl Failure {
    fn preserves_worker(&self) -> bool {
        matches!(
            self,
            Self::Protocol {
                code: -32602 | -32611,
                ..
            }
        )
    }
    fn verified_handoff(&self) -> bool {
        matches!(self, Self::Protocol {code, message} if *code==HANDOFF_CODE && message==HANDOFF_MESSAGE)
    }
    pub fn caller_rejected(&self, tool: &str) -> bool {
        tool == "list_files" && matches!(self, Self::Protocol { code: -32611, .. })
    }
    pub fn into_mcp(self) -> ErrorData {
        match self {
            Self::UnknownTool => ErrorData::invalid_params("Unknown tool", None),
            Self::Unavailable => {
                ErrorData::internal_error("Native radare2 backend unavailable", None)
            }
            Self::Selection => {
                ErrorData::internal_error("Program opened, but decompiler selection failed", None)
            }
            Self::Protocol { code, message } => {
                if let Ok(code) = i32::try_from(code) {
                    ErrorData::new(rmcp::model::ErrorCode(code), message, None)
                } else {
                    ErrorData::internal_error("Native radare2 protocol error", None)
                }
            }
        }
    }
    pub fn into_result(self, tool: &str) -> CallToolResult {
        let text = if self.caller_rejected(tool) {
            OPEN_FILE_REQUIRED.into()
        } else {
            self.into_mcp().message.into_owned()
        };
        CallToolResult::error(vec![ContentBlock::text(text)])
    }
}

struct Worker {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    next_id: u64,
    reusable: bool,
}

impl Worker {
    fn spawn(config: &EngineConfig) -> Result<Self, Failure> {
        let mut child = config.command().spawn().map_err(|_| Failure::Unavailable)?;
        let input = child.stdin.take().ok_or(Failure::Unavailable)?;
        let output = child.stdout.take().ok_or(Failure::Unavailable)?;
        Ok(Self {
            child,
            input: Some(input),
            output: BufReader::new(output),
            next_id: 1,
            reusable: false,
        })
    }

    async fn send(&mut self, message: Value) -> Result<(), Failure> {
        let mut data = serde_json::to_vec(&message).map_err(|_| Failure::Unavailable)?;
        if data.len() >= MAX_FRAME {
            return Err(Failure::Unavailable);
        }
        data.push(b'\n');
        let input = self.input.as_mut().ok_or(Failure::Unavailable)?;
        input
            .write_all(&data)
            .await
            .map_err(|_| Failure::Unavailable)?;
        input.flush().await.map_err(|_| Failure::Unavailable)
    }

    async fn read_frame(&mut self) -> Result<Value, Failure> {
        let mut frame = Vec::new();
        loop {
            let buffer = self
                .output
                .fill_buf()
                .await
                .map_err(|_| Failure::Unavailable)?;
            if buffer.is_empty() {
                return Err(Failure::Unavailable);
            }
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let take = newline.map_or(buffer.len(), |index| index + 1);
            if frame.len() + take > MAX_FRAME {
                return Err(Failure::Unavailable);
            }
            frame.extend_from_slice(&buffer[..take]);
            self.output.consume(take);
            if newline.is_some() {
                return serde_json::from_slice(&frame).map_err(|_| Failure::Unavailable);
            }
        }
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(Failure::Unavailable)?;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let response = self.read_frame().await?;
            if response["jsonrpc"] != "2.0" {
                return Err(Failure::Unavailable);
            }
            // Native stdio notifications have no id. Never accept another request's response.
            if response.get("id").is_none() && response.get("method").is_some() {
                continue;
            }
            if response["id"] != id {
                return Err(Failure::Unavailable);
            }
            if let Some(error) = response.get("error") {
                return Err(Failure::Protocol {
                    code: error["code"].as_i64().ok_or(Failure::Unavailable)?,
                    message: error["message"]
                        .as_str()
                        .ok_or(Failure::Unavailable)?
                        .to_owned(),
                });
            }
            return response.get("result").cloned().ok_or(Failure::Unavailable);
        }
    }

    async fn initialize(&mut self) -> Result<(), Failure> {
        let result = self
            .rpc(
                "initialize",
                json!({
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"briareus-radare2","version":env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        if !result.is_object()
            || result
                .get("protocolVersion")
                .and_then(Value::as_str)
                .is_none()
        {
            return Err(Failure::Unavailable);
        }
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        self.reusable = true;
        Ok(())
    }

    async fn terminate(&mut self) -> Result<(), Failure> {
        self.reusable = false;
        // A tainted worker must be reaped before its replacement can touch checkpoints.
        self.input.take();
        match self.child.try_wait().map_err(|_| Failure::Unavailable)? {
            Some(_) => Ok(()),
            None => {
                self.child.start_kill().map_err(|_| Failure::Unavailable)?;
                timeout(Duration::from_secs(10), self.child.wait())
                    .await
                    .map_err(|_| Failure::Unavailable)?
                    .map_err(|_| Failure::Unavailable)?;
                Ok(())
            }
        }
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, Failure> {
        // Cancellation drops the future, not the process ownership in State.
        self.reusable = false;
        let result = timeout(deadline, self.rpc(method, params))
            .await
            .map_err(|_| Failure::Unavailable)?;
        self.reusable = result.is_ok() || result.as_ref().is_err_and(Failure::preserves_worker);
        result
    }
}

#[derive(Default)]
struct State {
    worker: Option<Worker>,
    catalog: Option<Vec<Tool>>,
    selected_decompiler: Option<String>,
}

#[derive(Clone)]
pub struct Backend {
    config: Arc<EngineConfig>,
    state: Arc<Mutex<State>>,
}

impl Backend {
    pub fn new(config: EngineConfig) -> Self {
        Self {
            config: Arc::new(config),
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    async fn acquire<'a>(&self, state: &'a mut State) -> Result<&'a mut Worker, Failure> {
        let reuse = match state.worker.as_mut() {
            Some(worker) => {
                worker.reusable
                    && worker
                        .child
                        .try_wait()
                        .map_err(|_| Failure::Unavailable)?
                        .is_none()
            }
            None => false,
        };
        if !reuse {
            if let Some(worker) = state.worker.as_mut() {
                worker.terminate().await?;
            }
            state.worker = None;
            state.worker = Some(Worker::spawn(&self.config)?);
            let worker = state.worker.as_mut().ok_or(Failure::Unavailable)?;
            timeout(CATALOG_TIMEOUT, worker.initialize())
                .await
                .map_err(|_| Failure::Unavailable)??;
        }
        state.worker.as_mut().ok_or(Failure::Unavailable)
    }

    async fn catalog(&self, state: &mut State) -> Result<Vec<Tool>, Failure> {
        if let Some(tools) = &state.catalog {
            return Ok(tools.clone());
        }
        let worker = self.acquire(state).await?;
        let mut tools: Vec<Tool> = Vec::new();
        let mut names = HashSet::new();
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        loop {
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |value| json!({"cursor":value}));
            let result = worker
                .request("tools/list", params, CATALOG_TIMEOUT)
                .await?;
            let page: Vec<Tool> =
                serde_json::from_value(result.get("tools").cloned().ok_or(Failure::Unavailable)?)
                    .map_err(|_| Failure::Unavailable)?;
            for mut tool in page {
                if tools.len() >= MAX_TOOLS
                    || tool.name.is_empty()
                    || tool.name.len() > 128
                    || !tool
                        .name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                    || !names.insert(tool.name.to_string())
                {
                    worker.reusable = false;
                    return Err(Failure::Unavailable);
                }
                tool.title = Some(
                    tool.annotations
                        .as_ref()
                        .and_then(|a| a.title.clone())
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| display_title(&tool.name)),
                );
                tool.output_schema = None;
                tool.icons = None;
                let mut meta = MetaObject::new();
                meta.0.insert("fastmcp".into(), json!({"tags":[]}));
                tool.meta = Some(meta);
                tools.push(tool);
            }
            match result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                Some(next) if seen.len() < MAX_TOOLS && seen.insert(next.to_owned()) => {
                    cursor = Some(next.to_owned())
                }
                Some(_) => {
                    worker.reusable = false;
                    return Err(Failure::Unavailable);
                }
                None => break,
            }
        }
        state.catalog = Some(tools.clone());
        Ok(tools)
    }

    pub async fn tools(&self) -> Result<Vec<Tool>, Failure> {
        let mut state = self.state.lock().await;
        self.catalog(&mut state).await
    }

    async fn invoke(
        &self,
        state: &mut State,
        name: &str,
        arguments: Value,
    ) -> Result<CallToolResult, Failure> {
        let worker = self.acquire(state).await?;
        let result = match worker
            .request(
                "tools/call",
                json!({"name":name,"arguments":arguments}),
                self.config.call_timeout,
            )
            .await
        {
            Ok(result) => result,
            Err(error) => {
                if !worker.reusable {
                    worker.terminate().await?;
                }
                return Err(error);
            }
        };
        match serde_json::from_value(result) {
            Ok(result) => Ok(result),
            Err(_) => {
                worker.reusable = false;
                Err(Failure::Unavailable)
            }
        }
    }

    pub async fn call(&self, request: CallToolRequestParams) -> Result<CallToolResult, Failure> {
        let mut state = self.state.lock().await;
        let name = request.name.as_ref();
        if !self
            .catalog(&mut state)
            .await?
            .iter()
            .any(|tool| tool.name == name)
        {
            return Err(Failure::UnknownTool);
        }
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let checkpoint = self.config.checkpoint.is_some();
        let result = match self.invoke(&mut state, name, arguments.clone()).await {
            Err(error) if checkpoint && name == "open_file" && error.verified_handoff() => {
                self.invoke(&mut state, name, arguments.clone()).await?
            }
            other => other?,
        };
        if checkpoint && result.is_error != Some(true) {
            let text = text_content(&result);
            if name == "use_decompiler" && text.trim() == "ok" {
                if let Some(selector) = arguments["name"].as_str() {
                    state.selected_decompiler = Some(selector.to_owned());
                }
            } else if name == "open_file"
                && (text.starts_with("File opened successfully.")
                    || text.starts_with("File already opened"))
                && let Some(selector) = state.selected_decompiler.clone()
            {
                let selected = self
                    .invoke(&mut state, "use_decompiler", json!({"name":selector}))
                    .await?;
                if selected.is_error == Some(true) || text_content(&selected).trim() != "ok" {
                    return Err(Failure::Selection);
                }
            }
        }
        Ok(result)
    }

    pub async fn close(&self) {
        let mut state = self.state.lock().await;
        if let Some(worker) = state.worker.as_mut() {
            // Normal shutdown allows EOF-driven native cleanup before killing.
            worker.input.take();
            if timeout(Duration::from_secs(10), worker.child.wait())
                .await
                .is_err()
            {
                let _ = worker.terminate().await;
            }
        }
        state.worker = None;
    }
}

fn text_content(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| block.as_text().map(|text| text.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn display_title(name: &str) -> String {
    let mut capitalize = true;
    name.chars()
        .map(|ch| {
            let value = match ch {
                '_' | '-' => ' ',
                _ if capitalize => ch.to_ascii_uppercase(),
                _ => ch.to_ascii_lowercase(),
            };
            capitalize = !ch.is_ascii_alphabetic();
            value
        })
        .collect()
}
