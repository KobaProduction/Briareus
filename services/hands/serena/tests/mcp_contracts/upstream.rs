use super::*;

fn file(root: &Path, relative: &str, body: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn create_rust_fixture_project(root: &Path) {
    file(
        root,
        ".serena/project.yml",
        "project_name: fixture-rust\nlanguage_servers: [rust]\n",
    );
    file(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"libcrate\", \"appcrate\"]\nresolver = \"2\"\n",
    );
    create_fixture_library(root);
    create_fixture_app(root);
}

fn create_fixture_library(root: &Path) {
    file(
        root,
        "libcrate/Cargo.toml",
        "[package]\nname = \"fixture_lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    file(
        root,
        "libcrate/src/lib.rs",
        "pub fn shared_value() -> u32 { 41 }\n",
    );
}

fn create_fixture_app(root: &Path) {
    file(
        root,
        "appcrate/Cargo.toml",
        "[package]\nname = \"fixture_app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nfixture_lib = { path = \"../libcrate\" }\n",
    );
    file(
        root,
        "appcrate/src/main.rs",
        "use fixture_lib::shared_value;\nfn main() { assert_eq!(shared_value(), 41); }\n",
    );
}

fn create_python_fixture_project(root: &Path) {
    file(
        root,
        ".serena/project.yml",
        "project_name: fixture-python\nlanguage_servers: [python]\n",
    );
    file(
        root,
        "sample.py",
        "def python_fixture_value():\n    return 42\n",
    );
}

async fn assert_scoped_upstream_catalog(client: &Client) {
    let tools = client.list_all_tools().await.unwrap();
    assert_required_project_scopes(&tools);
    let mut names: Vec<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(names, EXPECTED_REAL_TOOL_NAMES);
    eprintln!("real upstream: {} scoped tools", tools.len());
}

const EXPECTED_REAL_TOOL_NAMES: &[&str] = &[
    "create_text_file",
    "delete_memory",
    "edit_memory",
    "find_declaration",
    "find_file",
    "find_implementations",
    "find_referencing_symbols",
    "find_symbol",
    "get_current_config",
    "get_diagnostics_for_file",
    "get_help",
    "get_symbols_overview",
    "initial_instructions",
    "insert_after_symbol",
    "insert_before_symbol",
    "list_dir",
    "list_memories",
    "list_projects",
    "onboarding",
    "read_file",
    "read_memory",
    "register_project",
    "rename_memory",
    "rename_symbol",
    "replace_content",
    "replace_in_files",
    "replace_symbol_body",
    "safe_delete_symbol",
    "search_for_pattern",
    "stop_project",
    "unregister_project",
    "write_memory",
];

fn assert_required_project_scopes(tools: &[rmcp::model::Tool]) {
    for name in [
        "get_symbols_overview",
        "find_symbol",
        "find_referencing_symbols",
        "replace_content",
    ] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .expect("upstream tool missing");
        assert!(
            tool.input_schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("project_id"))
        );
    }
    assert_hidden_upstream_tools(tools);
}

fn assert_hidden_upstream_tools(tools: &[rmcp::model::Tool]) {
    assert!(
        !tools.iter().any(|tool| {
            tool.name == "execute_shell_command" || tool.name == "activate_project"
        })
    );
}

async fn assert_rust_symbol_overview(client: &Client) {
    let symbols = success(
        client,
        "get_symbols_overview",
        json!({"project_id":"alpha","relative_path":"libcrate/src/lib.rs"}),
    )
    .await;
    assert!(
        content(&symbols).contains("shared_value"),
        "{}",
        content(&symbols)
    );
}

async fn assert_cross_crate_references(client: &Client) {
    let mut references = String::new();
    for _ in 0..10 {
        let result = find_fixture_references(client).await;
        references = content(&result);
        if result.is_error != Some(true) && references.contains("appcrate/src/main.rs") {
            break;
        }
        sleep(Duration::from_secs(2)).await;
    }
    assert!(
        references.contains("appcrate/src/main.rs"),
        "cross-crate references: {references}"
    );
}

async fn find_fixture_references(client: &Client) -> CallToolResult {
    call(
        client,
        "find_referencing_symbols",
        json!({
            "project_id":"alpha",
            "name_path":"shared_value",
            "relative_path":"libcrate/src/lib.rs"
        }),
    )
    .await
}

async fn assert_python_symbol_overview(client: &Client) {
    let symbols = success(
        client,
        "get_symbols_overview",
        json!({"project_id":"beta","relative_path":"sample.py"}),
    )
    .await;
    assert!(
        content(&symbols).contains("python_fixture_value"),
        "{}",
        content(&symbols)
    );
}

async fn assert_edit_rejections(client: &Client, rust: &Path) {
    let rejected = call(
        client,
        "replace_content",
        json!({
            "project_id":"alpha","relative_path":"libcrate/src/lib.rs",
            "needle":"41","repl":"99","mode":"literal"
        }),
    )
    .await;
    assert_eq!(rejected.is_error, Some(true), "{}", content(&rejected));
    assert_eq!(
        fs::read_to_string(rust.join("libcrate/src/lib.rs")).unwrap(),
        "pub fn shared_value() -> u32 { 42 }\n"
    );
    assert_guarded_edits_rejected(client, rust).await;
}

async fn assert_guarded_edits_rejected(client: &Client, rust: &Path) {
    file(rust, "guard.txt", "marker\nmarker\n");
    denied(
        client,
        "replace_content",
        json!({"project_id":"alpha","relative_path":"guard.txt","needle":"marker","repl":"changed","mode":"literal"}),
        "Expression matches 2 occurrences",
    ).await;
    denied(
        client,
        "replace_in_files",
        json!({"project_id":"alpha","relative_path":"guard.txt","needle":"marker","repl":"changed","mode":"literal","expected_count":3}),
        "NO changes were applied",
    ).await;
    assert_eq!(
        fs::read_to_string(rust.join("guard.txt")).unwrap(),
        "marker\nmarker\n"
    );
}

async fn assert_rust_edit_contract(client: &Client, rust: &Path) {
    success(
        client,
        "replace_content",
        json!({
            "project_id":"alpha","relative_path":"libcrate/src/lib.rs",
            "needle":"41","repl":"42","mode":"literal"
        }),
    )
    .await;
    assert_eq!(
        fs::read_to_string(rust.join("libcrate/src/lib.rs")).unwrap(),
        "pub fn shared_value() -> u32 { 42 }\n"
    );
    assert_edit_rejections(client, rust).await;
}

async fn stop_fixture_projects(client: &Client) {
    for id in ["alpha", "beta"] {
        success(client, "stop_project", json!({"project_id":id})).await;
        assert_eq!(states(client).await[id]["state"], "stopped");
    }
}

#[tokio::test]
#[ignore = "requires pinned external upstream Serena and operator-provisioned language servers"]
async fn real_upstream_symbols_references_and_edit() {
    let command =
        PathBuf::from(std::env::var_os("SERENA_REAL_COMMAND").expect("SERENA_REAL_COMMAND"));
    assert!(command.is_file());
    let mut fixture = Fixture::with_engine(2, &command).await;
    let rust = fixture.folder("alpha");
    let python = fixture.folder("beta");
    create_rust_fixture_project(&rust);
    create_python_fixture_project(&python);

    let client = fixture.connect().await;
    assert_real_upstream_contract(&client, &rust, &python).await;
    drop(client);
    fixture.stop().await;
}

async fn assert_real_upstream_contract(client: &Client, rust: &Path, python: &Path) {
    assert_scoped_upstream_catalog(client).await;
    register(client, "alpha", rust).await;
    register(client, "beta", python).await;
    assert_rust_symbol_overview(client).await;
    assert_cross_crate_references(client).await;
    assert_python_symbol_overview(client).await;
    assert_rust_edit_contract(client, rust).await;
    stop_fixture_projects(client).await;
    eprintln!(
        "real upstream: Rust symbols, cross-crate references, Pyright, edit and rejection passed"
    );
}
