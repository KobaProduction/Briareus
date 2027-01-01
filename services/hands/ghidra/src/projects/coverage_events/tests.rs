use super::*;

const PROJECT: &str = "ghp_0123456789abcdef01234567";

fn event(path: &str) -> Change {
    Change {
        project: PROJECT.into(),
        scope: Scope::Program(path.into()),
        effect: Effect::Edit,
    }
}

impl CoverageEvents {
    fn task_source(&self) -> mpsc::Receiver<Change> {
        let (changes, rx) = mpsc::channel(CAPACITY);
        assert!(
            self.0
                .set(Sender {
                    changes,
                    overflow: Arc::default()
                })
                .is_ok()
        );
        rx
    }
    pub(in crate::projects) fn test_tasks(&self) -> mpsc::Receiver<Value> {
        let mut rx = self.task_source();
        let (send, events) = mpsc::channel(CAPACITY);
        tokio::spawn(async move {
            while let Some(change) = rx.recv().await {
                if let Scope::Task(task) = change.scope
                    && send.send(task).await.is_err()
                {
                    break;
                }
            }
        });
        events
    }
}

fn local_bus() -> (CoverageEvents, mpsc::Receiver<Change>) {
    let events = CoverageEvents::default();
    let (changes, rx) = mpsc::channel(CAPACITY);
    let sender = Sender {
        changes,
        overflow: Arc::default(),
    };
    assert!(events.0.set(sender).is_ok());
    (events, rx)
}

fn project() -> Project {
    Project {
        name: "Stat".into(),
        path: "/test/Stat.gpr".into(),
    }
}

#[test]
fn burst_is_scoped_bounded_and_replayed_at_autosave() {
    let mut buffer = Buffer::default();
    for path in ["/B", "/A", "/B"] {
        buffer.push(event(path));
    }
    let expected = vec![json!({"project_id":PROJECT,"paths":["/A","/B"],"full":false})];
    assert_eq!(buffer.drain(false), expected);
    buffer.push(Change {
        project: PROJECT.into(),
        scope: Scope::Autosave,
        effect: Effect::Refresh,
    });
    assert_eq!(buffer.drain(false), expected);
}

#[test]
fn too_many_paths_force_project_refresh() {
    let mut buffer = Buffer::default();
    for n in 0..=MAX_PATHS {
        buffer.push(event(&format!("/{n}")));
    }
    assert_eq!(
        buffer.drain(false),
        [json!({"project_id":PROJECT,"paths":[],"full":true})]
    );
}

#[test]
fn overrun_recovers_globally_instead_of_losing_the_last_change() {
    let (events, mut rx) = local_bus();
    for _ in 0..=CAPACITY {
        events.send(event("/A"));
    }
    let mut buffer = Buffer::default();
    while let Ok(change) = rx.try_recv() {
        buffer.push(change);
    }
    let lost = events.0.get().unwrap().overflow.load(Ordering::Acquire);
    assert_eq!(buffer.drain(lost), [json!({"full":true})]);
}

const READS: &[&str] = &[
    crate::bulk::STATS,
    crate::bulk::READ,
    "/get_function_documentation",
    "/get_project_info",
    "/list_open_programs",
    "/decompile_function",
    "/disassemble_function",
    "/list_functions_enhanced",
    "/get_comment",
    "/get_function_variables",
    "/get_function_by_address",
    "/list_project_files",
    "/collect_firmware_guid_evidence",
];
const EDITS: &[&str] = &[
    crate::bulk::BATCH,
    "/apply_function_documentation",
    "/reanalyze",
    "/run_analysis",
    "/disassemble_bytes",
    "/save_program",
    "/set_comment",
    "/rename_function",
];

#[tokio::test]
async fn no_echo_for_reads_or_preflight() {
    let (events, mut rx) = local_bus();
    let args = BTreeMap::from([("program".into(), "/A".into())]);
    for path in READS {
        let call = ProjectCall::get(path, &args, Duration::ZERO);
        drop(events.watch(&project(), &call));
        assert!(rx.try_recv().is_err(), "read emitted: {path}");
    }
    let call = ProjectCall::get("/set_comment", &args, Duration::ZERO);
    let result = events
        .watch(&project(), &call)
        .run(async { Err(EngineError::Queue("busy")) })
        .await;
    assert!(result.is_err());
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn queued_changes_contain_only_verified_selectors() {
    let (events, mut rx) = local_bus();
    let args = BTreeMap::from([
        ("program".into(), "/A".into()),
        ("comment".into(), "hidden".into()),
    ]);
    for path in EDITS {
        let call = ProjectCall::get(path, &args, Duration::ZERO);
        let write = events
            .watch(&project(), &call)
            .run(async { Ok(json!({"success":true})) });
        write.await.unwrap();
        let change = rx.try_recv().unwrap();
        assert_eq!(change.project, project().id().unwrap());
        assert!(matches!(change.scope, Scope::Program(path) if path == "/A"));
    }
}

#[tokio::test]
async fn aborted_dispatch_and_unknown_paths_are_conservative() {
    let (events, mut rx) = local_bus();
    for selector in ["A", "/../A", "/", "/a//b"] {
        let args = BTreeMap::from([("program".into(), selector.into())]);
        let call = ProjectCall::get("/rename_function", &args, Duration::ZERO);
        let dispatch = events.watch(&project(), &call).run(std::future::pending());
        assert!(
            tokio::time::timeout(Duration::from_millis(1), dispatch)
                .await
                .is_err()
        );
        assert!(matches!(rx.try_recv().unwrap().scope, Scope::Project));
    }
}

async fn dispatch(path: &str, args: Value, reply: Value) -> Change {
    let (events, mut rx) = local_bus();
    let call = ProjectCall {
        method: Method::POST,
        path,
        query: &BTreeMap::new(),
        body: args.as_object(),
        timeout: Duration::ZERO,
    };
    events
        .watch(&project(), &call)
        .run(async { Ok(reply) })
        .await
        .unwrap();
    rx.try_recv().unwrap()
}

fn autosave(buffer: &mut Buffer) -> Vec<Value> {
    let (events, mut rx) = local_bus();
    events.saved(&project().id().unwrap());
    buffer.push(rx.try_recv().unwrap());
    buffer.drain(false)
}

#[tokio::test]
async fn close_uses_native_name_and_clears_only_closed_program() {
    let mut buffer = Buffer::default();
    for path in ["/A/Foo", "/B"] {
        buffer.push(dispatch("/rename_function", json!({"program":path}), json!({})).await);
    }
    buffer.drain(false);
    let response = json!({"success":true,"closed_count":1});
    let args = json!({"name":"/A/Foo","save":true});
    buffer.push(dispatch("/close_program", args, response).await);
    let id = project().id().unwrap();
    assert_eq!(
        buffer.drain(false),
        [json!({"project_id":id,"paths":["/A/Foo"],"full":false})]
    );
    let expected = json!({"project_id":id,"paths":["/B"],"full":false});
    assert_eq!(autosave(&mut buffer), [expected]);
}

#[tokio::test]
async fn inventory_and_copy_notifications_are_not_replayed_at_autosave() {
    let (events, mut rx) = local_bus();
    let mut buffer = Buffer::default();
    let id = project().id().unwrap();
    events.project(&id);
    buffer.push(rx.try_recv().unwrap());
    buffer.push(dispatch("/open_program", json!({"path":"/A/Foo"}), json!({})).await);
    let close = dispatch("/close_program", json!({"name":"Foo"}), json!({})).await;
    assert!(matches!(close.scope, Scope::Project));
    buffer.push(close);
    buffer.push(dispatch("/import_file", json!({}), json!({})).await);
    let full = json!({"project_id":id,"paths":[],"full":true});
    assert_eq!(buffer.drain(false), [full]);
    buffer.push(dispatch("/rename_function", json!({"program":"/B"}), json!({})).await);
    buffer.drain(false);
    let expected = json!({"project_id":id,"paths":["/B"],"full":false});
    assert_eq!(autosave(&mut buffer), [expected]);
    assert!(autosave(&mut buffer).is_empty());
}

#[tokio::test]
async fn confirmed_batch_save_clears_previous_slice() {
    let mut buffer = Buffer::default();
    let args = json!({"program":"/A"});
    let done = json!({"save_attempted":true, "saved":true,"completed":true});
    buffer.push(dispatch(crate::bulk::BATCH, args.clone(), json!({"completed":false})).await);
    assert!(!buffer.dirty.is_empty());
    buffer.push(dispatch(crate::bulk::BATCH, args, done).await);
    assert_eq!(buffer.drain(false)[0]["paths"], json!(["/A"]));
    assert!(autosave(&mut buffer).is_empty());
}

fn config() -> DiscoveryConfig {
    let valkey_url = std::env::var("VALKEY_URL").unwrap();
    let raw = valkey_url.strip_prefix("redis://127.0.0.1:").unwrap();
    let _: u16 = raw.strip_suffix("/0").unwrap().parse().unwrap();
    let config = DiscoveryConfig {
        enabled: false,
        valkey_url,
        username: std::env::var("VALKEY_USERNAME").unwrap_or("default".into()),
        password: std::env::var("VALKEY_PASSWORD").unwrap(),
        namespace: std::env::var("VALKEY_NAMESPACE").unwrap(),
        environment: std::env::var("DEPLOYMENT_ENVIRONMENT").unwrap(),
    };
    assert!(!config.password.is_empty() && !config.environment.is_empty());
    config
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an authenticated disposable Valkey on 127.0.0.1"]
async fn publish_fixture() {
    let config = config();
    let client = publisher::client(&config).unwrap();
    let mut connection = client.get_connection().unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    let mut sub = connection.as_pubsub();
    sub.subscribe(publisher::channel(&config).unwrap()).unwrap();
    let bus = CoverageEvents::default();
    bus.start(&config).unwrap();
    assert_eq!(read_message(&mut sub), json!({"full":true}));
    bus.send(event("/Boot/agent.elf"));
    bus.send(event("/Boot/agent.elf"));
    assert_eq!(
        read_message(&mut sub),
        json!({"project_id":PROJECT,"paths":["/Boot/agent.elf"],"full":false})
    );
}

fn read_message(sub: &mut redis::PubSub<'_>) -> Value {
    let msg = sub.get_message().unwrap();
    serde_json::from_slice(msg.get_payload_bytes()).unwrap()
}
