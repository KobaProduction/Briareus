use super::*;

fn fixture_job(id: &str) -> Value {
    json!({"job_id":id,"workspace_id":"fixture","label":"fixture","command":"true","cwd":"/workspace","interactive":false,"state":"completed","pid":null,"exit_code":0,"signal":null,"created_at":"2026-01-01T00:00:00Z","started_at":"2026-01-01T00:00:00Z","ended_at":"2026-01-01T00:00:01Z","duration_seconds":1.0,"output_bytes":20000,"output_truncated":false,"timeout_seconds":10.0})
}

impl ProviderFixture {
    async fn project_policy(&self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "project_session_settings" => Some(json!({
                "idle_timeout_seconds":*self.idle.lock().await,
                "auto_release_enabled":true,"source":"fixture",
            })),
            "set_project_idle_timeout" => {
                *self.idle.lock().await = args["idle_timeout_seconds"].as_f64().unwrap();
                Some(json!({"idle_timeout_seconds":*self.idle.lock().await,
                    "auto_release_enabled":true,"source":"fixture"}))
            }
            _ => None,
        }
    }

    fn analysis_projects(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "list_projects" => json!({"projects":[{
                "project_id":"ghp_fixture","name":"Fixture","path":"/projects/team/Fixture",
                "session":"active"}],"workers":[{"worker_index":0,"project_id":"ghp_fixture",
                "running":false,"assignment_token":"current"}]}),
            "project_session_info" => json!({"session":"active","project_id":args["project_id"]}),
            "list_project_files" => json!({"files":[]}),
            "list_active_programs" => json!({"programs":[{"name":"fixture.elf"}]}),
            "create_project" => json!({"project_id":"ghp_created","name":args["name"]}),
            "open_project" | "release_project_session" | "delete_project" => {
                json!({"project_id":args["project_id"],"ok":true})
            }
            _ => return None,
        })
    }

    fn analysis_workers(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "job_list" if args["compact"] == true => {
                json!({"jobs":[],"count":0,"journal_healthy":true,"project_id":args["project_id"]})
            }
            "job_cancel" if args["operation"] == "job_cancel" => {
                json!({"cancel_requested":true,"state":"accepted"})
            }
            "worker_heap_settings" | "set_worker_max_heap_mb" => {
                json!({"worker_index":args["worker_index"],"max_heap_mb":4096})
            }
            "set_worker_enabled" | "hard_stop_worker" | "start_worker" | "clear_worker_queue" => {
                json!({"worker_index":args["worker_index"],"ok":true})
            }
            _ => return None,
        })
    }

    fn analysis_coverage(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "query_actions" | "query_functions" => {
                let standard = name == "query_functions";
                match args["kind"].as_str()? {
                    "count" => Self::analysis_coverage_count(standard),
                    "list" => Self::analysis_coverage_listing(standard, args),
                    _ => return None,
                }
            }
            "measure_action_documentation" | "analyze_function_completeness" => {
                json!({"results":args["addresses"].as_str()?.split(',').map(|_|json!({
                    "effective_score":80,"completeness_score":50,"has_custom_name":true
                })).collect::<Vec<_>>()})
            }
            _ => return None,
        })
    }

    fn analysis_coverage_listing(standard: bool, args: &Value) -> Value {
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"].as_u64().unwrap_or(100) as usize;
        let values: Vec<_> = (offset..100.min(offset.saturating_add(limit)))
            .map(|index| json!({"address":format!("{index:04x}")}))
            .collect();
        if standard {
            json!({"functions":values})
        } else {
            json!({"actions":values})
        }
    }

    fn analysis_coverage_count(standard: bool) -> Value {
        if standard {
            json!({"function_count":100})
        } else {
            json!({"action_count":100})
        }
    }

    fn server_status(name: &str) -> Option<Value> {
        Some(match name {
            "terminal_status" => json!({"resources":{"available":true,"cpu_cores":2.0,
                "memory_bytes":1024,"pids_limit":100,"pids_current":10,"zombie_processes":0},
                "uid":1000,"gid":1000,"groups":[],"home":"/home/agent","workspace_root":"/workspace",
                "shell":"/bin/sh","workspaces":1,"jobs":{},"disk":{"total_bytes":10000,
                "used_bytes":2000,"free_bytes":8000},"tools":{},"serial_devices":[],
                "ssh_public_keys":[],"git_configured":false}),
            "workspace_list" => json!({"workspaces":[{"workspace_id":"fixture",
                "path":"projects/fixture","modified_at":"2026-01-01T00:00:00Z",
                "active_jobs":0}],"count":1}),
            "job_list" => json!({"jobs":[fixture_job("fixture")],"count":1,
                "total":1,"offset":0,"limit":100,"truncated":false}),
            _ => return None,
        })
    }

    fn server_jobs(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "job_status" | "job_cancel" => {
                fixture_job(args["job_id"].as_str().unwrap_or("fixture"))
            }
            "job_read" => json!({"job_id":args["job_id"],"cursor":args["cursor"],
                "next_cursor":20000,"output":"fixture output","total_output_bytes":20000,
                "state":"completed","eof":true,"output_truncated":false}),
            "job_delete" => json!({"job_id":args["job_id"],"deleted":true,
                "reason":"","freed_bytes":1}),
            "job_cleanup" => json!({"dry_run":false,"older_than_hours":args["older_than_hours"],
                "job_ids":[],"count":0,"candidate_bytes":0,"freed_bytes":0,"reason":""}),
            "workspace_delete" => json!({"workspace_id":args["workspace_id"],"deleted":true,
                "reason":"","freed_bytes":1}),
            _ => return None,
        })
    }

    fn browser_tool(name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "browser_status" => json!({"running":true,"pages":[{"page_id":"fixture-page"}]}),
            "browser_set_theme" => json!({"running":true,"color_scheme":args["color_scheme"]}),
            "browser_set_tab_policy" => json!({"running":true,"tab_policy":args}),
            "browser_set_viewport" => json!({"page_id":args["page_id"],
                "viewport":{"width":args["width"],"height":args["height"]},
                "requested_viewport":{"width":args["width"],"height":args["height"]},
                "viewport_revision":1}),
            "browser_debug_target" => json!({"page_id":args["page_id"],
                "target_id":"fixture-target","title":"Fixture","url":"https://example.test/"}),
            "browser_hard_stop" => json!({"stopped":true,"profile_preserved":true}),
            "browser_restart" => json!({"running":true}),
            _ => return None,
        })
    }

    async fn tool_result(&self, name: &str, args: &Value) -> Option<Value> {
        if name == "diagnostics" && args["topic"] == "mode" {
            let mode = self.analysis_mode.lock().await.clone();
            return Some(json!({"mode":if mode=="standard"{"standard"}else{"command"}}));
        }
        if let Some(value) = self.project_policy(name, args).await {
            return Some(value);
        }
        Self::analysis_projects(name, args)
            .or_else(|| Self::analysis_workers(name, args))
            .or_else(|| Self::analysis_coverage(name, args))
            .or_else(|| Self::server_status(name))
            .or_else(|| Self::server_jobs(name, args))
            .or_else(|| Self::browser_tool(name, args))
    }
}

impl ServerHandler for ProviderFixture {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let name = request.name.to_string();
        let args = Value::Object(request.arguments.unwrap_or_default());
        self.calls.lock().await.push((name.clone(), args.clone()));
        let native = fixture_operation(&name, &args)?;
        let result = self
            .tool_result(native, &args)
            .await
            .ok_or_else(|| ErrorData::invalid_params("unexpected fixture call", None))?;
        Ok(CallToolResponse::Complete(CallToolResult::structured(
            result,
        )))
    }
}

fn fixture_operation<'a>(name: &'a str, args: &'a Value) -> Result<&'a str, ErrorData> {
    Ok(match name {
        "project_read"
        | "job_query"
        | "job_control"
        | "project_session"
        | "project_create"
        | "project_delete"
        | "program_read"
        | "worker_control"
        | "worker_read"
        | "action_quality_read"
        | "function_quality_read" => args["operation"]
            .as_str()
            .ok_or_else(|| ErrorData::invalid_params("Closed fixture operation required", None))?,
        _ => name,
    })
}
