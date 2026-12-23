//! Gateway deployment / fail-closed process contracts from the retired Python fixture.
//! No production tokens, Docker or external OIDC provider are needed.
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use yaml_rust2::{Yaml, YamlLoader};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repository root")
        .to_path_buf()
}

fn gateway() -> PathBuf {
    root().join("services/gateway")
}

fn yaml_number(value: String) -> Value {
    let number: f64 = value.parse().expect("valid YAML number");
    assert!(
        number.is_finite(),
        "non-finite YAML numbers are not supported"
    );
    json!(number)
}

fn yaml_mapping(items: impl IntoIterator<Item = (Yaml, Yaml)>) -> Value {
    let mut fields = serde_json::Map::new();
    for (key, value) in items {
        let Yaml::String(key) = key else {
            panic!("Gateway Compose mapping keys must be strings")
        };
        fields.insert(key, yaml_value(value));
    }
    Value::Object(fields)
}

fn yaml_value(yaml: Yaml) -> Value {
    match yaml {
        Yaml::Null => Value::Null,
        Yaml::Boolean(value) => json!(value),
        Yaml::Integer(value) => json!(value),
        Yaml::Real(value) => yaml_number(value),
        Yaml::String(value) => json!(value),
        Yaml::Array(items) => Value::Array(items.into_iter().map(yaml_value).collect()),
        Yaml::Hash(items) => yaml_mapping(items),
        _ => panic!("unsupported Gateway Compose YAML"),
    }
}

fn model(path: &str) -> Value {
    let source = fs::read_to_string(gateway().join(path)).expect("owned Compose source");
    let mut documents = YamlLoader::load_from_str(&source).expect("valid owner YAML");
    assert_eq!(
        documents.len(),
        1,
        "Gateway Compose must contain one YAML document"
    );
    let document = yaml_value(documents.remove(0));
    assert!(
        document.is_object(),
        "Gateway Compose root must be a mapping"
    );
    document
}

fn spawn_rejected_gateway(args: &[&str], vars: &[(&str, String)]) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_briareus-gateway"))
        .args(args)
        .env_clear()
        .envs(vars.iter().map(|(key, value)| (*key, value.as_str())))
        .current_dir(root())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn built native Gateway binary")
}

fn verified_rejected_process(
    child: std::process::Child,
    status: std::process::ExitStatus,
    args: &[&str],
) -> Output {
    let output = child.wait_with_output().expect("capture Gateway process");
    assert_eq!(output.status, status);
    assert!(
        !output.status.success(),
        "Gateway unexpectedly accepted forbidden startup: args={args:?}"
    );
    output
}

fn child_failure(args: &[&str], vars: &[(&str, String)], timeout: Duration) -> Output {
    let mut child = spawn_rejected_gateway(args, vars);
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("poll Gateway process") {
            return verified_rejected_process(child, status, args);
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Gateway did not reject unsafe configuration within {timeout:?}: {args:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn collect_rust_entry(entry: fs::DirEntry, paths: &mut Vec<PathBuf>, pending: &mut Vec<PathBuf>) {
    let kind = entry.file_type().expect("Gateway source metadata");
    if kind.is_dir() {
        pending.push(entry.path());
    } else if kind.is_file() && entry.path().extension().is_some_and(|ext| ext == "rs") {
        paths.push(entry.path());
    }
}

fn all_rust_sources(directory: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).expect("enumerate Gateway Rust source") {
            collect_rust_entry(
                entry.expect("read Gateway source entry"),
                &mut paths,
                &mut pending,
            );
        }
    }
    assert!(!paths.is_empty(), "Gateway Rust sources must exist");
    paths
}

fn assert_no_pattern(source: &str, expression: &str, path: &Path) {
    assert!(
        !Regex::new(expression)
            .expect("valid source boundary regex")
            .is_match(source),
        "Gateway layer violation {expression} in {}",
        path.display()
    );
}

fn assert_gateway_ingress(local: &Value, service: &Value) {
    assert_eq!(service["command"], json!(["--public"]));
    assert_eq!(local["services"]["gateway"]["command"], json!(["--local"]));
    assert_eq!(
        local["services"]["gateway"]["ports"],
        json!(["127.0.0.1:18080:8000"])
    );
    for key in ["ports", "labels", "container_name", "hostname"] {
        assert!(service.get(key).is_none(), "Coolify must own {key}");
    }
}

fn assert_gateway_hardening(public: &Value, service: &Value) {
    assert_eq!(service["networks"], json!(["default"]));
    assert_eq!(
        public["networks"],
        json!({"default": {"external": true, "name": "briareus-v1-network"}})
    );
    assert_eq!(service["read_only"], true);
    assert_eq!(service["cap_drop"], json!(["ALL"]));
    assert!(!service["user"].as_str().unwrap().contains("root"));
    assert!(
        service["environment"]
            .get("GATEWAY_PRIVATE_PREVIEW")
            .is_none()
    );
}

fn assert_required_gateway_inputs(service: &Value) {
    for name in [
        "OIDC_ISSUER_URL",
        "OIDC_AUDIENCE",
        "BRIAREUS_NODE_ID",
        "VALKEY_PASSWORD",
    ] {
        assert!(
            service["environment"][name]
                .as_str()
                .is_some_and(|value| value.contains(":?"))
        );
    }
}

#[test]
fn only_public_coolify_entrypoint_owns_ingress() {
    let local = model("docker-compose.yaml");
    let public = model("docker-compose.coolify.yaml");
    let services = public["services"].as_object().expect("services mapping");
    assert_eq!(services.len(), 1);
    let service = &services["gateway"];
    assert_gateway_ingress(&local, service);
    assert_gateway_hardening(&public, service);
    assert_required_gateway_inputs(service);
}

fn assert_docker_copy_inputs(line: &str) {
    if !line.starts_with("COPY ") || line.contains("--from=") {
        return;
    }
    let fields = line.split_whitespace().collect::<Vec<_>>();
    for source in &fields[1..fields.len() - 1] {
        assert!(
            root().join(source).exists(),
            "missing Docker input: {source}"
        );
        assert!(
            !source.contains("tests/fixtures/"),
            "fixtures must not ship to production"
        );
        assert!(
            !source.ends_with(".py"),
            "Python must not enter the Gateway image"
        );
    }
}

#[test]
fn docker_context_contains_only_native_source() {
    let recipe = fs::read_to_string(gateway().join("Dockerfile")).unwrap();
    let ignored = fs::read_to_string(gateway().join("Dockerfile.dockerignore")).unwrap();
    assert!(recipe.contains("USER 10001:10001"));
    assert!(recipe.lines().any(|line| {
        let Some((_, arguments)) = line.split_once("cargo build ") else {
            return false;
        };
        let flags: Vec<_> = arguments.split_whitespace().collect();
        flags.contains(&"--release") && flags.contains(&"--locked")
    }));
    assert!(ignored.contains("**/target/**"));
    for line in recipe.lines() {
        assert_docker_copy_inputs(line);
    }
}

fn assert_source_layer(path: &Path, src: &Path, source: &str) {
    if path.file_name().unwrap() != "config.rs" {
        assert_no_pattern(source, r"env::(?:var|vars|args)", path);
    }
    let in_domain = path.starts_with(src.join("domain"));
    let in_application = path.starts_with(src.join("application"));
    if in_domain || in_application {
        for pattern in [
            r"\b(?:axum|reqwest|openidconnect|rmcp)::",
            r"\b(?:presentation|infrastructure)::",
            r"\bserde_json::(?:Value|json!)",
        ] {
            assert_no_pattern(source, pattern, path);
        }
    }
    if in_domain {
        assert_no_pattern(source, r"\bapplication::", path);
    }
}

fn assert_browser_layer(src: &Path) {
    let browser = src.join("presentation/browser_sessions.rs");
    let http = fs::read_to_string(&browser).unwrap();
    assert_no_pattern(&http, r"\bopenidconnect::", &browser);
    assert_no_pattern(
        &http,
        r"\b(?:Store|Entry|Pending|resolve_session)\b",
        &browser,
    );
    assert!(!http.contains("error.to_string().as_str()"));
    assert!(http.contains("BrowserSessionService"));
    assert!(
        fs::read_to_string(src.join("main.rs"))
            .unwrap()
            .contains("briareus_gateway::run()")
    );
}

#[test]
fn configuration_and_inner_layer_boundaries() {
    let src = gateway().join("src");
    for path in all_rust_sources(&src) {
        let source = fs::read_to_string(&path).expect("read Rust source");
        assert_source_layer(&path, &src, &source);
    }
    assert_browser_layer(&src);
}

#[test]
fn gateway_detail_capture_requires_explicit_deployment_selection() {
    for input in ["docker-compose.yaml", "docker-compose.coolify.yaml"] {
        let config = model(input);
        assert_eq!(
            config["services"]["gateway"]["environment"]["GATEWAY_MCP_DETAIL_CAPTURE"],
            "${GATEWAY_MCP_DETAIL_CAPTURE:-}"
        );
    }
}

fn assert_gateway_public_urls(env: &serde_json::Map<String, Value>, local: &Value) {
    assert_eq!(env["SERVICE_URL_GATEWAY_8000"], "/");
    assert_eq!(env["SERVICE_URL_GATEWAY"], "${SERVICE_URL_GATEWAY}");
    assert!(!env.contains_key("MCP_PUBLIC_BASE_URL"));
    let local_env = &local["services"]["gateway"]["environment"];
    assert_eq!(local_env["SERVICE_URL_GATEWAY"], "${SERVICE_URL_GATEWAY:?}");
    assert!(local_env.get("MCP_PUBLIC_BASE_URL").is_none());
    assert_eq!(env["CONTROL_PANEL_URL"], "http://control-panel-api:8000");
    assert_eq!(env["CONTROL_PANEL_UI_URL"], "http://control-panel-ui:8080");
    assert_eq!(env["VALKEY_URL"], "redis://valkey:6379/0");
}

fn assert_required_public_identity(env: &serde_json::Map<String, Value>) {
    for key in [
        "OIDC_ISSUER_URL",
        "OIDC_AUDIENCE",
        "BRIAREUS_NODE_ID",
        "BRIAREUS_SERVICE_TOKEN",
        "VALKEY_PASSWORD",
        "DEPLOYMENT_ENVIRONMENT",
        "OIDC_CLIENT_ID",
        "OIDC_PROVISIONING_TOKEN",
    ] {
        assert_eq!(env[key], format!("${{{key}:?}}"));
    }
    assert_eq!(
        env["MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL"],
        "${MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL:-}"
    );
}

fn assert_retired_identity_inputs_absent(env: &serde_json::Map<String, Value>) {
    for key in [
        "OIDC_PANEL_CLIENT_ID",
        "OIDC_CLIENT_SECRET",
        "OIDC_BROWSER_CLIENT_ID",
        "OIDC_INTROSPECTION_CLIENT_ID",
        "OIDC_INTROSPECTION_CLIENT_SECRET",
        "MACHINE_OAUTH_CLIENT_ID",
        "MACHINE_OAUTH_CLIENT_SECRET",
        "OIDC_RESOURCE_CLIENT_ID",
        "OIDC_RESOURCE_CLIENT_SECRET",
        "OIDC_SCOPES",
    ] {
        assert!(!env.contains_key(key), "retired identity config {key}");
    }
}

#[test]
fn public_gateway_owns_identity_configuration_contract() {
    let public = model("docker-compose.coolify.yaml");
    let env = public["services"]["gateway"]["environment"]
        .as_object()
        .expect("public environment");
    let local = model("docker-compose.yaml");
    assert_gateway_public_urls(env, &local);
    assert_required_public_identity(env);
    assert_retired_identity_inputs_absent(env);
}

const DISCONNECTED_LOCAL_ENV: [(&str, &str); 14] = [
    ("BIND_HOST", "0.0.0.0"),
    ("BRIAREUS_NODE_ID", "test"),
    ("CONTROL_PANEL_URL", "http://127.0.0.1:1"),
    ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1"),
    ("OIDC_ISSUER_URL", "http://127.0.0.1:1"),
    ("OIDC_AUDIENCE", "synthetic-project"),
    ("BRIAREUS_SERVICE_TOKEN", "synthetic-private-service"),
    ("OIDC_TOKEN_VERIFICATION", "jwt"),
    ("OIDC_JWT_ALGORITHMS", "RS256"),
    ("VALKEY_PASSWORD", "synthetic-valkey-password"),
    ("VALKEY_URL", "redis://127.0.0.1:1/0"),
    ("DEPLOYMENT_ENVIRONMENT", "test"),
    ("OIDC_CLIENT_ID", "synthetic-public"),
    ("OIDC_PROVISIONING_TOKEN", "synthetic-existing-provisioner"),
];

fn disconnected_local_env(port: u16) -> Vec<(&'static str, String)> {
    let mut env = BTreeMap::<&str, String>::new();
    for (key, value) in DISCONNECTED_LOCAL_ENV {
        env.insert(key, value.into());
    }
    env.insert("PORT", port.to_string());
    env.insert("SERVICE_URL_GATEWAY", format!("http://127.0.0.1:{port}"));
    env.into_iter().collect()
}

#[test]
fn isolated_local_launch_fails_closed_when_identity_provider_is_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("allocate local-only port");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let vars = disconnected_local_env(port);
    let output = child_failure(&["--local"], &vars, Duration::from_secs(15));
    assert!(
        !text(&output).contains("requires"),
        "unexpected configuration rejection: {}",
        text(&output)
    );
}

#[test]
fn local_launch_refuses_shadow_test_target_overrides() {
    let vars = [
        ("BIND_HOST", "0.0.0.0".into()),
        ("VALKEY_PASSWORD", "synthetic-valkey-password".into()),
        ("OIDC_ISSUER_URL", "http://127.0.0.1:1".into()),
        ("GATEWAY_TEST_TARGETS_JSON", "{}".into()),
    ];
    let output = child_failure(&["--local"], &vars, Duration::from_secs(5));
    assert!(
        text(&output).contains("forbids test fixture target overrides"),
        "{}",
        text(&output)
    );
}

struct UnsafeLaunchCase {
    args: &'static [&'static str],
    changes: &'static [(&'static str, &'static str)],
}

const UNSAFE_LAUNCH_CASES: [UnsafeLaunchCase; 5] = [
    UnsafeLaunchCase {
        args: &["--local"],
        changes: &[],
    },
    UnsafeLaunchCase {
        args: &[],
        changes: &[("GATEWAY_TEST_MODE", "true"), ("BIND_HOST", "0.0.0.0")],
    },
    UnsafeLaunchCase {
        args: &["--local"],
        changes: &[("BIND_HOST", "0.0.0.0")],
    },
    UnsafeLaunchCase {
        args: &["--local"],
        changes: &[("GATEWAY_TEST_MODE", "true")],
    },
    UnsafeLaunchCase {
        args: &["--public"],
        changes: &[("GATEWAY_TEST_MODE", "true")],
    },
];

fn assert_unsafe_launch_rejected(args: &[&str], changes: &[(&str, &str)]) {
    let base = [
        ("BIND_HOST", "127.0.0.1".into()),
        ("BRIAREUS_NODE_ID", "test".into()),
        ("CONTROL_PANEL_URL", "http://127.0.0.1:1".into()),
        ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".into()),
    ];
    let mut env: BTreeMap<&str, String> = base.into();
    for (key, value) in changes {
        env.insert(key, (*value).into());
    }
    let vars: Vec<_> = env.into_iter().collect();
    let output = child_failure(args, &vars, Duration::from_secs(5));
    assert!(
        text(&output).contains("Gateway requires"),
        "case {args:?} {changes:?}: {}",
        text(&output)
    );
}

#[test]
fn process_rejects_unsafe_launch_modes_before_network_access() {
    for case in UNSAFE_LAUNCH_CASES {
        assert_unsafe_launch_rejected(case.args, case.changes);
    }
}

#[test]
fn bundled_test_source_does_not_depend_on_python() -> io::Result<()> {
    let source = fs::read_to_string(gateway().join("Dockerfile"))?;
    assert!(!source.contains("pip install") && !source.contains("uv sync"));
    Ok(())
}
