use briareus_compose::{
    coolify_model, materialize, object, owner_paths, parse, read, render, resolve,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}
fn owners() -> Vec<PathBuf> {
    owner_paths(&root().join("services")).unwrap()
}
fn values(v: &Value) -> Vec<&Value> {
    v.as_array().map(|a| a.iter().collect()).unwrap_or_default()
}
fn mount(v: &Value) -> (String, String, String, bool) {
    if let Some(s) = v.as_str() {
        let (source, target) = s.split_once(':').unwrap();
        return (source.into(), target.into(), "volume".into(), false);
    }
    (
        v["source"].as_str().unwrap().into(),
        v["target"].as_str().unwrap().into(),
        v["type"].as_str().unwrap_or("volume").into(),
        v["read_only"].as_bool().unwrap_or(false),
    )
}
fn mounts(service: &Value) -> Vec<(String, String, String, bool)> {
    values(&service["volumes"]).into_iter().map(mount).collect()
}
fn mapping_or_empty(v: &Value) -> BTreeMap<String, Value> {
    if v.is_null() {
        return BTreeMap::new();
    }
    object(v)
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

#[test]
fn every_owned_entrypoint_is_current_and_round_trips() {
    let root = root();
    let paths = owners();
    assert!(paths.len() >= 15);
    assert_eq!(
        materialize(&root, true).unwrap(),
        paths.len() + owner_paths(&root.join("engines")).unwrap().len()
    );
    for path in paths {
        let expected = render(&root, &path).unwrap();
        let generated = path.with_file_name("docker-compose.coolify.yaml");
        assert_eq!(fs::read_to_string(&generated).unwrap(), expected);
        assert_eq!(
            parse(&expected).unwrap(),
            coolify_model(resolve(&root, &path).unwrap()).unwrap()
        );
    }
}

#[test]
fn volume_names_workspace_paths_and_external_ownership() {
    let mut shared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut consumers = BTreeSet::new();
    for path in owners() {
        let generic = resolve(&root(), &path).unwrap();
        let model = read(&path.with_file_name("docker-compose.coolify.yaml")).unwrap();
        let original = mapping_or_empty(&generic["volumes"]);
        let deployed = mapping_or_empty(&model["volumes"]);
        assert_eq!(
            original.keys().collect::<Vec<_>>(),
            deployed.keys().collect::<Vec<_>>()
        );
        for (name, volume) in deployed {
            let physical = volume["name"].as_str().unwrap();
            if path.parent().unwrap().ends_with("ghidra")
                && ["ghidra-projects", "ghidra-control"].contains(&name.as_str())
            {
                assert_eq!(volume["external"], true);
                assert_eq!(
                    physical,
                    if name == "ghidra-projects" {
                        "${GHIDRA_PROJECTS_VOLUME}"
                    } else {
                        "${GHIDRA_DATA_VOLUME}"
                    }
                );
                assert_eq!(volume, original[&name]);
                continue;
            }
            if path.parent().unwrap().ends_with("serena") && name == "serena-state" {
                assert_eq!(volume["external"], true);
                assert_eq!(physical, "${SERENA_STATE_VOLUME}");
                assert_eq!(volume, original[&name]);
                continue;
            }
            let suffix = physical
                .strip_prefix("briareus-v1-${DEPLOYMENT_ENVIRONMENT}-")
                .expect("canonical volume name");
            assert!(
                !suffix.is_empty()
                    && suffix
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            );
            let mut expected = original[&name].clone();
            expected["name"] = json!(
                expected["name"]
                    .as_str()
                    .unwrap()
                    .replace("${DEPLOYMENT_ENVIRONMENT:?}", "${DEPLOYMENT_ENVIRONMENT}")
            );
            if ["workspace", "browser-profile", "browser-transfers"].contains(&name.as_str()) {
                assert_eq!(volume["external"], true);
                assert!(!physical.contains("local"));
                shared.entry(name).or_default().insert(physical.into());
                expected["external"] = json!(true);
            } else {
                assert!(!volume["external"].as_bool().unwrap_or(false));
            }
            assert_eq!(volume, expected);
        }
        for (name, service) in object(&model["services"]).unwrap() {
            let expected: Vec<_> = mounts(&generic["services"][name])
                .into_iter()
                .map(|mut m| {
                    if m.0 == "workspace" && m.1 == "${SERVER_MOUNT_PATH:-/workspace}" {
                        m.1 = "/workspace".into();
                    }
                    m
                })
                .collect();
            assert_eq!(mounts(service), expected, "{name}");
            assert_eq!(
                service["environment"]["DEPLOYMENT_ENVIRONMENT"],
                "${DEPLOYMENT_ENVIRONMENT:?}"
            );
            if expected
                .iter()
                .any(|m| m.0 == "workspace" && m.1 == "/workspace" && m.2 == "volume" && !m.3)
            {
                consumers.insert(name.as_str().to_owned());
                assert_eq!(service["environment"]["SERVER_MOUNT_PATH"], "/workspace");
                if service["environment"]
                    .get("BROWSER_DOWNLOADS_PATH")
                    .is_some()
                {
                    assert_eq!(
                        service["environment"]["BROWSER_DOWNLOADS_PATH"],
                        "/workspace/browser/downloads"
                    );
                }
            }
        }
    }
    assert_eq!(
        shared.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from(["workspace", "browser-profile", "browser-transfers"])
    );
    assert!(shared.values().all(|names| names.len() == 1));
    assert_eq!(
        consumers,
        BTreeSet::from(
            [
                "chromium",
                "control-panel-api",
                "github-mcp-hand",
                "gitlab-mcp-hand",
                "server-mcp-hand",
                "playwright-mcp-hand",
                "ghidra-mcp-hand"
            ]
            .map(str::to_owned)
        )
    );
}

#[test]
fn destination_and_public_route_are_not_duplicated() {
    let mut routes = vec![];
    for path in owners() {
        let model = read(&path.with_file_name("docker-compose.coolify.yaml")).unwrap();
        assert!(model.get("secrets").is_none());
        assert!(model["networks"].get("briareus-private").is_none());
        for (name, service) in object(&model["services"]).unwrap() {
            assert!(service.get("ports").is_none() && service.get("secrets").is_none());
            for key in object(&service["environment"]).unwrap().keys() {
                assert!(!key.ends_with("_FILE"));
                if key.starts_with("SERVICE_URL_") && key != "SERVICE_URL_GATEWAY" {
                    routes.push((name.clone(), key.clone()));
                }
            }
            if let Some(build) = service.get("build").and_then(Value::as_object) {
                assert!(
                    build
                        .get("args")
                        .and_then(|a| a.get("BRIAREUS_RUNTIME_BASE"))
                        .is_none()
                );
                let text = serde_json::to_string(build).unwrap();
                assert!(
                    !text.contains("BRIAREUS_GHIDRA_SOURCE_DIR")
                        && !text.contains("BRIAREUS_SOURCE_DIR")
                );
            }
        }
    }
    assert_eq!(
        routes,
        vec![("gateway".into(), "SERVICE_URL_GATEWAY_8000".into())]
    );
}
#[test]
fn identity_inputs_remain_owned_by_gateway() {
    let root = root();
    let api = read(&root.join("services/control-panel/api/docker-compose.coolify.yaml")).unwrap();
    let env = object(&api["services"]["control-panel-api"]["environment"]).unwrap();
    assert_eq!(env["BRIAREUS_SERVICE_TOKEN"], "${BRIAREUS_SERVICE_TOKEN:?}");
    assert!(!env.keys().any(|k| {
        ["OIDC_", "MCP_OAUTH_", "ZITADEL_", "MACHINE_OAUTH_"]
            .iter()
            .any(|p| k.starts_with(p))
    }));
    for k in [
        "CONTROL_PANEL_PUBLIC_BASE_URL",
        "MCP_PUBLIC_BASE_URL",
        "BRIAREUS_NODE_ID",
        "CONTROL_PANEL_SESSION_SECRET",
    ] {
        assert!(!env.contains_key(k));
    }
    let gateway = read(&root.join("services/gateway/docker-compose.coolify.yaml")).unwrap();
    let env = object(&gateway["services"]["gateway"]["environment"]).unwrap();
    assert_eq!(env["SERVICE_URL_GATEWAY"], "${SERVICE_URL_GATEWAY}");
    assert_eq!(env["OIDC_ISSUER_URL"], "${OIDC_ISSUER_URL:?}");
    for k in [
        "MCP_PUBLIC_BASE_URL",
        "MCP_ALLOWED_HOSTS",
        "MCP_ALLOWED_ORIGINS",
        "OAUTH_ENABLED",
        "OIDC_ALLOW_LOCAL_HTTP",
    ] {
        assert!(!env.contains_key(k));
    }
}

#[test]
fn appium_hand_has_no_control_panel_runtime_environment_or_dependency() {
    let root = root();
    let owner = root.join("services/hands/appium/docker-compose.yaml");
    let generic = read(&owner).unwrap();
    let expanded = resolve(&root, &owner).unwrap();
    let deployed = read(&root.join("services/hands/appium/docker-compose.coolify.yaml")).unwrap();
    assert_eq!(deployed, coolify_model(expanded.clone()).unwrap());

    for (stage, model) in [
        ("owner", generic),
        ("resolved", expanded),
        ("coolify", deployed),
    ] {
        let service = &model["services"]["appium-mcp-hand"];
        let env = object(&service["environment"]).unwrap();
        for forbidden in [
            "CONTROL_PANEL_URL",
            "CONTROL_PANEL_UI_URL",
            "BRIAREUS_SERVICE_TOKEN",
            "PANEL_API_URL",
        ] {
            assert!(
                !env.contains_key(forbidden),
                "{stage}: Appium must not receive {forbidden}"
            );
        }
        assert!(
            service.get("depends_on").is_none(),
            "{stage}: independent startup"
        );
        assert!(
            service.get("extends").is_none(),
            "{stage}: no inherited panel inputs"
        );
        assert_eq!(
            env.get("RUST_MCP_DISCOVERY_ENABLED"),
            Some(&json!("true")),
            "{stage}: keep independent service discovery"
        );
        assert_eq!(
            env.get("VALKEY_URL"),
            Some(&json!("redis://valkey:6379/0")),
            "{stage}: retain private discovery"
        );
        assert_eq!(
            service["restart"], "unless-stopped",
            "{stage}: keep standalone lifecycle"
        );
        assert!(
            service["healthcheck"]["test"].is_array(),
            "{stage}: retain standalone healthcheck"
        );
    }
}

#[test]
fn appium_profiles_mount_uses_static_coolify_safe_operator_file() {
    let root = root();
    let owner = root.join("services/hands/appium/docker-compose.yaml");
    for (stage, model) in [
        ("owner", read(&owner).unwrap()),
        ("resolved", resolve(&root, &owner).unwrap()),
        (
            "coolify",
            read(&root.join("services/hands/appium/docker-compose.coolify.yaml")).unwrap(),
        ),
    ] {
        let mounts = mounts(&model["services"]["appium-mcp-hand"]);
        assert!(
            mounts.contains(&(
                "/etc/briareus/appium/profiles.json".into(),
                "/etc/briareus-appium/profiles.json".into(),
                "bind".into(),
                true,
            )),
            "{stage}: Appium must bind the approved read-only operator profile"
        );
        assert!(
            mounts.iter().all(|(source, _, _, _)| !source.contains('$')),
            "{stage}: Coolify must not parse variable substitutions in volume sources"
        );
        assert!(
            !model["services"]["appium-mcp-hand"]["environment"]
                .as_object()
                .unwrap()
                .contains_key("APPIUM_PROFILES_HOST_PATH"),
            "{stage}: path is an operator-managed file, not a runtime variable"
        );
    }
}
#[test]
fn valkey_is_ram_only_and_retains_previous_disk_volume() {
    let root = root();
    let path = root.join("services/dependencies/docker-compose.yaml");
    let generic = read(&path).unwrap();
    let models = [generic.clone(), coolify_model(generic).unwrap()];
    for model in models {
        let valkey = &model["services"]["valkey"];
        let command = valkey["command"][2].as_str().unwrap();
        assert!(command.contains(r#"exec valkey-server --appendonly no --save "" --dir /run/valkey --aclfile /tmp/briareus-valkey.acl"#));
        assert_eq!(
            valkey["tmpfs"],
            json!(["/run/valkey:rw,noexec,nosuid,nodev,size=16m,mode=1777"])
        );
        assert_eq!(
            mounts(valkey),
            vec![("valkey-data".into(), "/data".into(), "volume".into(), true)]
        );
        assert!(
            model["volumes"]["valkey-data"]["name"]
                .as_str()
                .unwrap()
                .ends_with("-valkey")
        );
        assert_eq!(valkey["user"], "valkey");
        assert!(valkey.get("ports").is_none());
        assert_eq!(
            model["services"]["postgres"]["volumes"],
            json!(["postgres-data:/var/lib/postgresql/data"])
        );
        assert!(
            mounts(&model["services"]["chromium"])
                .iter()
                .any(|m| m.0 == "browser-profile" && m.1 == "/browser")
        );
    }
}

#[test]
fn rendering_does_not_mutate_generic_model() {
    let generic = read(&root().join("services/dependencies/docker-compose.yaml")).unwrap();
    let before = generic.clone();
    coolify_model(generic.clone()).unwrap();
    assert_eq!(generic, before);
    let chromium = &generic["services"]["chromium"];
    assert!(
        chromium["volumes"]
            .as_array()
            .unwrap()
            .contains(&json!("workspace:${SERVER_MOUNT_PATH:-/workspace}"))
    );
    assert_eq!(
        chromium["environment"]["BROWSER_DOWNLOADS_PATH"],
        "${SERVER_MOUNT_PATH:-/workspace}/browser/downloads"
    );
}
#[test]
fn flattened_github_keeps_build_paths_and_required_inputs() {
    let root = root();
    let model = coolify_model(
        resolve(
            &root,
            &root.join("services/hands/svc/github/docker-compose.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    let service = &model["services"]["github-mcp-hand"];
    let env = &service["environment"];
    assert!(model.get("name").is_none() && service.get("extends").is_none());
    for key in [
        "BRIAREUS_SERVICE_TOKEN",
        "VALKEY_PASSWORD",
        "DEPLOYMENT_ENVIRONMENT",
    ] {
        assert_eq!(env[key], format!("${{{key}:?}}"));
    }
    assert_eq!(env["SERVER_MOUNT_PATH"], "/workspace");
    assert_eq!(service["build"]["context"], "../../../..");
    assert_eq!(
        service["build"]["dockerfile"],
        "services/hands/svc/github/Dockerfile"
    );
    assert_eq!(service["volumes"][0]["target"], "/workspace");
    assert_eq!(service["healthcheck"]["retries"], 20);
}
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "briareus-compose-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn template_resolution_ignores_env_files_and_preserves_interpolation() {
    let fixture = Fixture::new();
    fs::write(
        fixture.0.join(".env"),
        "UNTERMINATED=\"not-a-valid-env-file\n",
    )
    .unwrap();
    let path = fixture.0.join("docker-compose.yaml");
    fs::write(&path,format!("services:\n  provider:\n    extends:\n      file: {}\n      service: mcp-service\n    image: example.test/provider:test\n    environment:\n      TZ: UTC\nnetworks:\n  briareus-private:\n    external: true\n",root().join("deploy/templates/mcp-service.yaml").display())).unwrap();
    let model = coolify_model(resolve(&root(), &path).unwrap()).unwrap();
    assert_eq!(model["services"]["provider"]["restart"], "unless-stopped");
    assert_eq!(model["services"]["provider"]["environment"]["TZ"], "UTC");
    assert_eq!(
        model["services"]["provider"]["environment"]["VALKEY_PASSWORD"],
        "${VALKEY_PASSWORD:?}"
    );
    // Exercise a list environment too; unset entries must not be inherited.
    let model =
        coolify_model(parse("services:\n  a:\n    environment: [A=value]\n").unwrap()).unwrap();
    assert_eq!(model["services"]["a"]["environment"]["A"], "value");
    assert!(coolify_model(parse("services:\n  a:\n    environment: [A]\n").unwrap()).is_err());
}
#[test]
fn bad_sources_and_stale_outputs_fail_closed() {
    let fixture = Fixture::new();
    let path = fixture.0.join("docker-compose.yaml");
    for content in [
        "services: {}\n",
        "services:\n  a:\n    extends:\n      file: missing.yaml\n      service: base\n",
        "services:\n  a:\n    extends: string\n",
    ] {
        fs::write(&path, content).unwrap();
        assert!(resolve(&fixture.0, &path).is_err());
    }
    fs::write(
        fixture.0.join("base.yaml"),
        "services:\n  base:\n    extends:\n      file: other.yaml\n      service: other\n",
    )
    .unwrap();
    fs::write(
        &path,
        "services:\n  a:\n    extends:\n      file: base.yaml\n      service: base\n",
    )
    .unwrap();
    assert!(resolve(&fixture.0, &path).is_err());
    assert!(parse("services: {}\n---\nservices: {}\n").is_err());
    assert!(parse("1: value\n").is_err());
    assert!(
        coolify_model(parse("services: {a: {}}\nvolumes: {workspace: {}}\n").unwrap()).is_err()
    );
    let owner = fixture.0.join("services/a");
    fs::create_dir_all(&owner).unwrap();
    fs::write(
        owner.join("docker-compose.yaml"),
        "services:\n  a:\n    image: example.test/a\n",
    )
    .unwrap();
    assert!(materialize(&fixture.0, true).is_err());
    assert_eq!(materialize(&fixture.0, false).unwrap(), 1);
    assert_eq!(materialize(&fixture.0, true).unwrap(), 1);
    fs::write(owner.join("docker-compose.coolify.yaml"), "stale: true\n").unwrap();
    assert!(materialize(&fixture.0, true).is_err());
}

#[test]
fn portable_validation_covers_all_owned_and_fixture_models_without_docker() {
    use briareus_compose::{compose_paths, validate};
    let root = root();
    let paths = compose_paths(&root).unwrap();
    let expected = 1
        + (owners().len() + owner_paths(&root.join("engines")).unwrap().len()) * 2
        + owner_paths(&root.join("tests/fixtures")).unwrap().len();
    assert_eq!(paths.len(), expected);
    assert_eq!(paths.iter().collect::<BTreeSet<_>>().len(), expected);
    assert!(paths.contains(&root.join("docker-compose.yaml")));
    assert!(paths.contains(&root.join("tests/fixtures/zitadel/docker-compose.yaml")));
    assert_eq!(validate(&root).unwrap(), expected);
    // Launch the real CLI with no Docker (or other executable) on PATH.
    let binary = option_env!("CARGO_BIN_EXE_briareus-compose")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(format!("briareus-compose{}", std::env::consts::EXE_SUFFIX))
        });
    let output = std::process::Command::new(binary)
        .current_dir(&root)
        .env_clear()
        .env("PATH", "")
        .arg("--validate")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains(&format!("validated {expected} Compose entrypoints"))
    );
}

#[test]
fn explicit_docker_conformance_is_config_only_for_every_entrypoint() {
    use briareus_compose::{compose_paths, docker_config_command};
    let root = root();
    for path in compose_paths(&root).unwrap() {
        let cmd = docker_config_command(&root, &path);
        assert_eq!(cmd.get_program(), "docker");
        assert_eq!(cmd.get_current_dir(), Some(root.as_path()));
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args[0], "compose");
        assert_eq!(args[1], "--file");
        assert_eq!(args[2], path.as_os_str());
        assert_eq!(
            args[3..],
            [
                "config",
                "--no-interpolate",
                "--no-env-resolution",
                "--no-path-resolution",
                "--quiet"
            ]
        );
    }
}

#[test]
fn actual_reference_outside_owned_scope_is_rejected() {
    let fixture = Fixture::new();
    let outside = Fixture::new();
    let base = outside.0.join("base.yaml");
    fs::write(&base, "services:\n  base:\n    image: fixture:test\n").unwrap();
    let path = fixture.0.join("docker-compose.yaml");
    fs::write(
        &path,
        format!(
            "services:\n  a:\n    extends:\n      file: {}\n      service: base\n",
            base.display()
        ),
    )
    .unwrap();
    assert!(
        resolve(&fixture.0, &path)
            .unwrap_err()
            .to_string()
            .contains("escapes repository")
    );
}

#[cfg(unix)]
#[test]
fn docker_mode_invokes_only_config_and_propagates_failure() {
    use briareus_compose::compose_paths;
    use std::os::unix::fs::PermissionsExt;
    let root = root();
    let fixture = Fixture::new();
    let docker = fixture.0.join("docker");
    let log = fixture.0.join("calls");
    fs::write(
        &docker,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$CALL_LOG\"\nexit \"${MOCK_STATUS:-0}\"\n",
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let binary = option_env!("CARGO_BIN_EXE_briareus-compose")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(format!("briareus-compose{}", std::env::consts::EXE_SUFFIX))
        });
    let run = |status: &str| {
        std::process::Command::new(&binary)
            .current_dir(&root)
            .env_clear()
            .env("PATH", &fixture.0)
            .env("CALL_LOG", &log)
            .env("MOCK_STATUS", status)
            .arg("--validate-docker")
            .output()
            .unwrap()
    };
    assert!(run("0").status.success());
    let paths = compose_paths(&root).unwrap();
    let expected = paths.iter().map(|path| format!("compose --file {} config --no-interpolate --no-env-resolution --no-path-resolution --quiet", path.display())).collect::<Vec<_>>();
    let actual = fs::read_to_string(&log).unwrap();
    assert_eq!(
        actual.lines().collect::<Vec<_>>(),
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    fs::write(&log, "").unwrap();
    assert!(!run("1").status.success());
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
}

#[test]
fn serena_engine_is_private_and_shares_only_the_existing_volumes() {
    let root = root();
    let path = root.join("engines/serena/docker-compose.yaml");
    let engine = read(&path.with_file_name("docker-compose.coolify.yaml")).unwrap();
    assert_eq!(
        fs::read_to_string(path.with_file_name("docker-compose.coolify.yaml")).unwrap(),
        render(&root, &path).unwrap()
    );
    let hand = read(&root.join("services/hands/serena/docker-compose.coolify.yaml")).unwrap();
    assert_eq!(engine["volumes"], hand["volumes"]);
    assert_eq!(
        engine["volumes"]["serena-state"]["name"],
        "${SERENA_STATE_VOLUME}"
    );
    assert_eq!(engine["volumes"]["serena-state"]["external"], true);
    let worker = &engine["services"]["serena-engine"];
    let adapter = &hand["services"]["serena-mcp-hand"];
    for field in ["ports", "secrets", "expose"] {
        assert!(worker.get(field).is_none());
    }
    assert!(
        worker["environment"]
            .get("BRIAREUS_SERVICE_TOKEN")
            .is_none()
    );
    assert_eq!(worker["user"], adapter["user"]);
    assert!(mounts(adapter).iter().any(|m| m.0 == "workspace" && m.3));
    assert!(mounts(worker).iter().any(|m| m.0 == "workspace" && !m.3));
}
