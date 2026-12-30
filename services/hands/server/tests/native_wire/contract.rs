use super::*;

fn catalog_fields_match(expected: &[Value], actual: &[Value]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (definition, tool) in expected.iter().zip(actual) {
        let name = definition["name"].as_str().unwrap();
        names.insert(name.to_owned());
        for (key, value) in definition.as_object().unwrap() {
            assert_eq!(
                tool.get(key),
                Some(value),
                "Server MCP tool={name} field={key}"
            );
        }
    }
    names
}

pub(super) async fn inspect_catalog(client: &mut McpClient) -> BTreeSet<String> {
    let listing = client.request("tools/list", json!({})).await;
    let tools = listing["result"]["tools"]
        .as_array()
        .expect("tools/list result");
    let mut expected: Vec<Value> =
        serde_json::from_str(include_str!("../../src/tools.json")).unwrap();
    expected.push(json!(briareus_guidance::help::tool()));
    assert_eq!(
        tools.len(),
        expected.len(),
        "Server public MCP tool catalog size"
    );
    let names = catalog_fields_match(&expected, tools);
    assert_eq!(names.len(), 32);
    names
}
struct ToolChecks<'a> {
    client: &'a mut McpClient,
    seen: BTreeSet<String>,
}

impl<'a> ToolChecks<'a> {
    fn new(client: &'a mut McpClient) -> Self {
        Self {
            client,
            seen: BTreeSet::new(),
        }
    }

    async fn call(&mut self, name: &'static str, args: Value, error: bool) -> Value {
        self.seen.insert(name.into());
        self.client.tool(name, args, error).await
    }

    async fn workflow_and_workspace(&mut self) {
        let help = self
            .call("get_help", json!({"tool":"get_help"}), false)
            .await;
        assert_eq!(help["name"], "get_help");
        let workflow = self.call("read_project_workflow", json!({}), false).await;
        assert!(
            workflow["result"]
                .as_str()
                .is_some_and(|text| text.contains("name: server-project-workflow"))
        );
        self.call("file_status", json!({}), false).await;
        self.call("workspace_list", json!({}), false).await;
        self.call("workspace_create", json!({"workspace_id":"fixture"}), false)
            .await;
        self.call("workspace_info", json!({"workspace_id":"fixture"}), false)
            .await;
        self.call("file_mkdir", json!({"path":"projects/fixture/test"}), false)
            .await;
    }

    async fn assert_file_digest(&mut self, path: &str) {
        let hash = format!("{:x}", Sha256::digest(b"abc"));
        assert_eq!(
            self.call("file_hash", json!({"path":path}), false).await["sha256"],
            hash
        );
    }

    async fn assert_written_file(&mut self, path: &str) {
        self.call(
            "file_write_text",
            json!({"path":path,"content":"abc"}),
            false,
        )
        .await;
        assert_eq!(
            self.call("file_info", json!({"path":path}), false).await["size_bytes"],
            3
        );
        assert_eq!(
            self.call("file_read", json!({"path":path}), false).await["data_base64"],
            "YWJj"
        );
        self.assert_file_digest(path).await;
    }

    async fn assert_appended_file(&mut self, path: &str) {
        self.call(
            "file_write",
            json!({
                "path":path,"data_base64":STANDARD.encode(b"d"),"offset":3
            }),
            false,
        )
        .await;
        assert_eq!(
            self.call("file_read", json!({"path":path}), false).await["data_base64"],
            "YWJjZA=="
        );
    }

    async fn file_content(&mut self) {
        let path = "projects/fixture/test/a.txt";
        self.assert_written_file(path).await;
        assert_eq!(
            self.call("file_list", json!({"path":"projects/fixture/test"}), false,)
                .await["count"],
            1
        );
        self.assert_appended_file(path).await;
    }

    async fn copy_and_move_file(&mut self, path: &str) {
        self.call(
            "file_copy",
            json!({
                "source":path,"destination":format!("{path}.copy")
            }),
            false,
        )
        .await;
        self.call(
            "file_move",
            json!({
                "source":format!("{path}.copy"),"destination":format!("{path}.move")
            }),
            false,
        )
        .await;
        self.call("file_delete", json!({"path":format!("{path}.move")}), false)
            .await;
    }

    async fn file_mutations(&mut self) {
        let path = "projects/fixture/test/a.txt";
        self.copy_and_move_file(path).await;
        self.call(
            "file_ingest",
            json!({
                "file":{"download_url":"https://127.0.0.1/secret"},
                "destination":format!("{path}.ingest")
            }),
            true,
        )
        .await;
    }

    async fn cache_status(&mut self) {
        let inventory = self.call("build_cache_status", json!({}), false).await;
        assert!(inventory["entries"].is_array());
        // Synthetic mount is not canonical SSD: even dry-run must fail closed.
        self.call("build_cache_prune", json!({"apply":false}), true)
            .await;
    }

    async fn assert_initial_registry(&mut self) {
        self.call("terminal_status", json!({}), false).await;
        let status = self.call("terminal_status", json!({}), false).await;
        assert_eq!(status["workspaces"], 1);
        assert_eq!(
            self.call("workspace_list", json!({}), false).await["workspaces"][0]["workspace_id"],
            "fixture"
        );
        assert_eq!(
            self.call("job_list", json!({}), false).await["jobs"],
            json!([])
        );
    }

    async fn initial_terminal(&mut self) {
        self.assert_initial_registry().await;
        let exec = self
            .call(
                "terminal_exec",
                json!({
                    "workspace_id":"fixture","command":"printf wire-ok","timeout_seconds":100
                }),
                false,
            )
            .await;
        assert_eq!(exec["stdout"], "wire-ok");
        assert_eq!(exec["exit_code"], 0);
        assert_eq!(exec["timeout_seconds"].as_f64(), Some(10.0));
    }

    async fn policy_get(&self, http: &reqwest::Client, admin: &str) {
        let response = http
            .get(admin)
            .header(header::HOST, "server-mcp-hand:8000")
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let initial: Value = response.json().await.unwrap();
        assert_eq!(initial["revision"], 1);
        assert_eq!(initial["policy"]["max_exec_timeout_seconds"], 10);
    }

    async fn policy_write(
        http: &reqwest::Client,
        admin: &str,
        revision: u64,
        timeout: u64,
        expected: reqwest::StatusCode,
    ) {
        let response = http
            .put(admin)
            .header(header::HOST, "server-mcp-hand:8000")
            .bearer_auth(TOKEN)
            .json(&json!({"revision":revision,"policy":policy(timeout)}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }

    async fn assert_timeout(&mut self, expected: f64) {
        let result = self
            .call(
                "terminal_exec",
                json!({
                    "workspace_id":"fixture","command":"true"
                }),
                false,
            )
            .await;
        assert_eq!(result["timeout_seconds"].as_f64(), Some(expected));
    }

    async fn owner_policy(&mut self, shared: &Arc<Mutex<FixtureState>>, origin: &str) {
        // The synthetic OTLP collector is not an execution-policy authority.
        let admin = format!("{origin}/internal/server/terminal-policy");
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        self.policy_get(&http, &admin).await;
        Self::policy_write(&http, &admin, 1, 7, reqwest::StatusCode::OK).await;
        self.assert_timeout(7.0).await;
        Self::policy_write(&http, &admin, 1, 10, reqwest::StatusCode::CONFLICT).await;
        Self::policy_write(&http, &admin, 2, 10, reqwest::StatusCode::OK).await;
        self.assert_timeout(10.0).await;
        assert_no_panel_policy_reads(shared);
    }

    async fn configure_started_job(&mut self, id: &str) {
        self.call("job_status", json!({"job_id":id}), false).await;
        self.call("job_list", json!({"workspace_id":"fixture"}), false)
            .await;
        self.call(
            "job_resize",
            json!({"job_id":id,"cols":90,"rows":24}),
            false,
        )
        .await;
        self.call(
            "job_write",
            json!({"job_id":id,"data":"wire-fixture\n"}),
            false,
        )
        .await;
    }

    async fn start_interactive_job(&mut self) -> String {
        let job = self
            .call(
                "job_start",
                json!({
                    "workspace_id":"fixture",
                    "command":"read line; printf 'received:%s' \"$line\"; sleep 20",
                    "interactive":true
                }),
                false,
            )
            .await;
        let id = job["job_id"].as_str().expect("native job_id").to_owned();
        self.configure_started_job(&id).await;
        id
    }

    async fn next_output(&mut self, id: &str, cursor: u64) -> Value {
        self.call(
            "job_read",
            json!({
                "job_id":id,"cursor":cursor,"wait_seconds":0.5
            }),
            false,
        )
        .await
    }

    fn extend_output(output: &mut String, cursor: &mut u64, read: &Value) -> bool {
        if let Some(chunk) = read["output"].as_str() {
            output.push_str(chunk);
        }
        *cursor = read["next_cursor"].as_u64().unwrap_or(*cursor);
        output.contains("received:wire-fixture")
    }

    async fn receive_interactive_output(&mut self, id: &str) {
        let mut cursor = 0_u64;
        let mut output = String::new();
        for _ in 0..15 {
            let read = self.next_output(id, cursor).await;
            if Self::extend_output(&mut output, &mut cursor, &read) {
                break;
            }
        }
        assert!(
            output.contains("received:wire-fixture"),
            "PTY process data: {output}"
        );
    }

    async fn assert_job_cancelled(&mut self, job: Value) {
        assert_eq!(
            self.call("job_status", job.clone(), false).await["state"],
            "running"
        );
        assert_eq!(
            self.call("job_cancel", job.clone(), false).await["state"],
            "cancelled"
        );
        self.call("job_wait", job.clone(), false).await;
        assert_eq!(self.call("job_delete", job, false).await["deleted"], true);
    }

    async fn finish_interactive_job(&mut self, id: &str) {
        self.call(
            "terminal_exec",
            json!({
                "workspace_id":"fixture","command":"true"
            }),
            true,
        )
        .await;
        self.assert_job_cancelled(json!({"job_id":id})).await;
    }

    async fn assert_invalid_file_calls(&mut self) {
        self.call("file_info", json!({"path":"../../outside"}), true)
            .await;
        self.call("file_info", json!({"path":"missing-file"}), true)
            .await;
        self.call("file_status", json!({"unexpected":true}), true)
            .await;
    }

    async fn cleanup_and_errors(&mut self) {
        assert_eq!(
            self.call("job_cleanup", json!({"dry_run":true}), false)
                .await["dry_run"],
            true
        );
        assert_eq!(
            self.call("workspace_delete", json!({"workspace_id":"fixture"}), false)
                .await["deleted"],
            true
        );
        self.call("workspace_create", json!({"workspace_id":"fixture"}), false)
            .await;
        self.call("job_cleanup", json!({}), false).await;
        self.call("workspace_delete", json!({"workspace_id":"fixture"}), false)
            .await;
        self.assert_invalid_file_calls().await;
    }
}

pub(super) fn assert_no_panel_policy_reads(shared: &Arc<Mutex<FixtureState>>) {
    let state = shared.lock().unwrap();
    assert_eq!(state.unexpected_http, 0, "unexpected Panel HTTP callback");
    assert!(
        !state
            .reads
            .iter()
            .any(|key| key.contains(":system:runtime:terminal")),
        "Server must not request the retired terminal permission cache"
    );
}

pub(super) async fn exercise_tools(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    origin: &str,
) -> BTreeSet<String> {
    let mut session = ToolChecks::new(client);
    session.workflow_and_workspace().await;
    session.file_content().await;
    session.file_mutations().await;
    session.cache_status().await;
    session.initial_terminal().await;
    session.owner_policy(shared, origin).await;
    let job = session.start_interactive_job().await;
    session.receive_interactive_output(&job).await;
    session.finish_interactive_job(&job).await;
    session.cleanup_and_errors().await;
    session.seen
}
async fn inspect_skill_resource(client: &mut McpClient) -> String {
    let resources = client.request("resources/list", json!({})).await;
    assert!(
        resources["result"]["resources"]
            .as_array()
            .is_some_and(|items| items
                .iter()
                .any(|entry| entry["uri"] == "skill://server-project-workflow/SKILL.md"))
    );
    let uri = "skill://server-project-workflow/SKILL.md";
    let skill = client.request("resources/read", json!({"uri":uri})).await;
    let content = skill["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(content.contains("name: server-project-workflow"));
    content.to_owned()
}

async fn inspect_skill_manifest(client: &mut McpClient, content: &str) {
    let manifest = client
        .request(
            "resources/read",
            json!({
                "uri":"skill://server-project-workflow/_manifest"
            }),
        )
        .await;
    let manifest: Value =
        serde_json::from_str(manifest["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(manifest["files"][0]["size"], content.len());
    assert_eq!(
        manifest["files"][0]["hash"],
        format!("sha256:{:x}", Sha256::digest(content.as_bytes()))
    );
}

async fn inspect_prompts(client: &mut McpClient) {
    let prompts = client.request("prompts/list", json!({})).await;
    assert!(!prompts["result"]["prompts"].as_array().unwrap().is_empty());
    let prompt = client
        .request("prompts/get", json!({"name":"project_workflow"}))
        .await;
    assert!(!prompt["result"]["messages"].as_array().unwrap().is_empty());
}

async fn inspect_prompt_and_skills(client: &mut McpClient) {
    inspect_prompts(client).await;
    let skills = client.request("skills/list", json!({})).await;
    assert!(
        skills["result"]["skills"]
            .as_array()
            .is_some_and(|skills| !skills.is_empty())
    );
    let skill = client
        .request(
            "skills/get",
            json!({"uri":"skill://server-project-workflow/SKILL.md"}),
        )
        .await;
    assert!(
        skill.get("error").is_none_or(|error| error.is_null()),
        "skills/get: {skill}"
    );
}

async fn inspect_workflow_tool(client: &mut McpClient) {
    let fallback = client.tool("read_project_workflow", json!({}), false).await;
    assert!(
        fallback["result"]
            .as_str()
            .is_some_and(|text| text.contains("name: server-project-workflow"))
    );
}

pub(super) async fn exercise_resources(client: &mut McpClient) {
    let content = inspect_skill_resource(client).await;
    inspect_skill_manifest(client, &content).await;
    inspect_prompt_and_skills(client).await;
    inspect_workflow_tool(client).await;
}
