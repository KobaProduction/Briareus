use super::*;

pub(super) struct WireFixture {
    pub(super) native: Native,
    pub(super) backend: Backend,
    pub(super) client: RunningService<RoleClient, ()>,
    pub(super) public_task: JoinHandle<()>,
    pub(super) upstream_task: JoinHandle<()>,
}

impl WireFixture {
    pub(super) async fn start() -> Self {
        let native = Native::new();
        let (backend, upstream_task) = start_upstream(native.clone()).await;
        let (client, public_task) = start_public(backend.clone()).await;
        Self {
            native,
            backend,
            client,
            public_task,
            upstream_task,
        }
    }

    pub(super) fn request(name: &'static str, args: Value) -> CallToolRequestParams {
        CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone())
    }

    pub(super) async fn invoke(&self, name: &'static str, args: Value) -> CallToolResult {
        self.client
            .peer()
            .call_tool(Self::request(name, args))
            .await
            .unwrap()
    }

    pub(super) async fn structured(&self, name: &'static str, args: Value) -> Value {
        self.invoke(name, args).await.structured_content.unwrap()
    }

    pub(super) async fn assert_initial_catalog(&self) {
        let tools = self.client.peer().list_all_tools().await.unwrap();
        assert!(tools.iter().any(|tool| tool.name == "query_actions"));
        assert!(tools.iter().any(|tool| tool.name == "diagnostics"));
        assert!(!tools.iter().any(|tool| tool.name == "list_functions"));
        assert!(tools.iter().any(|tool| tool.name == "job_query"));
        assert!(!tools.iter().any(|tool| tool.name == "job_status"));
        assert!(!tools.iter().any(|tool| tool.name == "load_tool_group"));
        let missing = self
            .structured(
                "diagnostics",
                json!({"topic":"check","subject":"firmware_read"}),
            )
            .await;
        assert_eq!(missing["results"]["firmware_read"]["status"], "not_found");
    }

    fn retired_requests() -> [(&'static str, Value); 7] {
        [
            ("load_tool_group", json!({"group":"analysis"})),
            ("list_tool_groups", json!({})),
            ("check_tools", json!({"tools":"list_actions"})),
            ("query_actions", json!({"kind":"list","project_id":"alpha"})),
            (
                "list_actions",
                json!({"project_id":"alpha","program":"a.elf"}),
            ),
            (
                "get_inbound_action_links",
                json!({"project_id":"alpha","program":"a.elf","action":"main"}),
            ),
            (
                "get_xrefs_to",
                json!({"project_id":"alpha","program":"a.elf","address":"mem:1000"}),
            ),
        ]
    }

    pub(super) async fn assert_retired_and_incomplete_calls_never_reach_native(&self) {
        let count = self.native.calls.load(Ordering::SeqCst);
        for (name, args) in Self::retired_requests() {
            let response = self
                .client
                .peer()
                .call_tool(Self::request(name, args))
                .await;
            assert!(response.is_err() || response.is_ok_and(|value| value.is_error == Some(true)));
        }
        assert_eq!(self.native.calls.load(Ordering::SeqCst), count);
    }

    pub(super) async fn assert_catalog_added(&self) {
        self.native.catalog_generation.store(1, Ordering::SeqCst);
        let found = self
            .structured(
                "diagnostics",
                json!({"topic":"search","subject":"firmware_guid_relations"}),
            )
            .await;
        assert_eq!(found["matches"][0]["name"], "firmware_read");
    }

    pub(super) async fn assert_group_views(&self) {
        let groups = self
            .structured("diagnostics", json!({"topic":"capabilities"}))
            .await;
        assert!(
            groups["groups"]
                .as_array()
                .unwrap()
                .iter()
                .any(Self::contains_guid_tool)
        );
        self.assert_public_help().await;
    }

    pub(super) async fn assert_public_help(&self) {
        let help = self
            .structured(
                "diagnostics",
                json!({
                    "topic":"help", "subject":"firmware_read",
                    "operation":"get_firmware_guid_relations"
                }),
            )
            .await;
        assert_eq!(help["owner"], "ghidra");
        assert_eq!(help["family"], "firmware_read");
        assert_eq!(help["operation_id"], "get_firmware_guid_relations");
        self.assert_help_equivalence(&help).await;
    }

    pub(super) async fn assert_help_equivalence(&self, help: &Value) {
        let calls = self.native.calls.load(Ordering::SeqCst);
        self.assert_help_family().await;
        let detail = self
            .structured(
                "get_help",
                json!({
                    "tool":"firmware_read", "operation":"get_firmware_guid_relations"
                }),
            )
            .await;
        assert_eq!(&detail, help);
        assert_eq!(self.native.calls.load(Ordering::SeqCst), calls);
    }

    pub(super) async fn assert_help_family(&self) {
        let family = self
            .structured("get_help", json!({"tool":"firmware_read"}))
            .await;
        assert!(
            family["operations"]
                .as_array()
                .unwrap()
                .contains(&json!("get_firmware_guid_relations"))
        );
    }

    fn contains_guid_tool(group: &Value) -> bool {
        group["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|tool| tool == "firmware_read"))
    }

    pub(super) async fn assert_catalog_removed_without_native_dispatch(&self) {
        self.native.catalog_generation.store(0, Ordering::SeqCst);
        let removed = self
            .structured(
                "diagnostics",
                json!({"topic":"check","subject":"firmware_read"}),
            )
            .await;
        assert_eq!(removed["results"]["firmware_read"]["status"], "not_found");
        assert_eq!(self.native.calls.load(Ordering::SeqCst), 0);
    }

    pub(super) async fn assert_concurrent_native_forwarding(&self) {
        let (a, b) = tokio::join!(
            self.invoke(
                "query_actions",
                json!({"kind":"list","project_id":"alpha","program":"a.elf"})
            ),
            self.invoke(
                "query_actions",
                json!({"kind":"list","project_id":"beta","program":"b.elf"})
            ),
        );
        Self::assert_forwarded_actions(a, b);
        assert_eq!(self.native.max_in_flight.load(Ordering::SeqCst), 2);
    }

    fn assert_forwarded_actions(a: CallToolResult, b: CallToolResult) {
        let a = a.structured_content.unwrap();
        let b = b.structured_content.unwrap();
        assert_eq!(a["project"], "alpha");
        assert_eq!(b["project"], "beta");
        assert_eq!(a["actions"][0]["action_name"], "native_f");
        assert_eq!(
            a["actions"][0]["behavior"],
            "int native_f(void) { return 1; }"
        );
    }

    pub(super) async fn assert_read_only_reference_families(&self) {
        let call = self
            .structured(
                "query_action_links",
                json!({
                    "project_id":"alpha", "program":"a.elf", "direction":"inbound", "action":"main"
                }),
            )
            .await;
        assert_eq!(call["actions"][0]["action_name"], "native_f");
        self.assert_outbound_references().await;
        self.assert_invalid_reference_never_reaches_native().await;
    }

    async fn assert_outbound_references(&self) {
        let refs = self
            .structured(
                "query_references",
                json!({
                    "project_id":"alpha", "program":"a.elf",
                    "direction":"outbound", "address":"mem:1000"
                }),
            )
            .await;
        assert!(refs.is_object());
    }

    pub(super) async fn assert_invalid_reference_never_reaches_native(&self) {
        let called = self.native.calls.load(Ordering::SeqCst);
        let invalid = self
            .client
            .peer()
            .call_tool(Self::request(
                "query_action_links",
                json!({
                    "project_id":"alpha","program":"a.elf","direction":"wrong","action":"main"
                }),
            ))
            .await;
        assert!(invalid.is_err() || invalid.is_ok_and(|value| value.is_error == Some(true)));
        assert_eq!(self.native.calls.load(Ordering::SeqCst), called);
    }

    pub(super) async fn assert_opaque_jobs_and_native_name_denial(&self) {
        let status = self
            .structured(
                "job_query",
                json!({"operation":"job_status","job_id":"test-job"}),
            )
            .await;
        assert_eq!(status["output"], "{\"functions\": []}");
        let denied = self
            .invoke(
                "list_functions",
                json!({"project_id":"alpha","program":"a.elf"}),
            )
            .await;
        assert_eq!(denied.is_error, Some(true));
        assert_eq!(self.native.calls.load(Ordering::SeqCst), 3);
    }

    pub(super) async fn shutdown(mut self) {
        let _ = self.client.close_with_timeout(Duration::from_secs(2)).await;
        self.backend.close().await;
    }
}

impl Drop for WireFixture {
    fn drop(&mut self) {
        self.public_task.abort();
        self.upstream_task.abort();
    }
}
