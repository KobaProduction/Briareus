use super::*;

fn dictionary_diagnostics(catalog: &Catalog, args: Value) -> Value {
    catalog
        .local("diagnostics", args.as_object().unwrap())
        .unwrap()
        .unwrap()
}

fn project_metadata_catalog(mode: VocabularyMode) -> Catalog {
    let project = native_tool("list_projects", "projects", json!({}), json!([]));
    Catalog::with_mode(vec![project], mode).unwrap()
}

#[test]
fn dictionary_descriptions_follow_mode_without_catalog_or_schema_growth() {
    let command = project_metadata_catalog(VocabularyMode::Command);
    let standard = project_metadata_catalog(VocabularyMode::Standard);
    let c = &command.get("diagnostics").unwrap().tool;
    let s = &standard.get("diagnostics").unwrap().tool;
    assert_eq!(command.tools().len(), 3);
    assert_eq!(command.tools().len(), standard.tools().len());
    assert_eq!(c.input_schema, s.input_schema);
    assert_eq!(c.name, s.name);
    assert_diagnostics_dictionary(&command, c, "action", "function");
    assert_diagnostics_dictionary(&standard, s, "function", "action");
}

fn assert_diagnostics_dictionary(catalog: &Catalog, tool: &Tool, own: &str, other: &str) {
    let help = dictionary_diagnostics(catalog, json!({"topic":"help","subject":"diagnostics"}));
    assert_eq!(help["description"], json!(tool.description));
    let description = help["description"].as_str().unwrap();
    assert!(description.contains(catalog.mode().as_str()));
    assert_eq!(help["vocabulary"], catalog.mode().as_str());
    assert_eq!(help["owner"], "analysis-g");
    assert!(catalog.get("diagnostics").unwrap().native_name.is_empty());
    let terms = dictionary_diagnostics(catalog, json!({"topic":"vocabulary"}));
    assert!(terms.get(own).is_some() && terms.get(other).is_none());
}

fn inert_metadata_descriptor() -> Tool {
    native_tool(
        "describe_function_metadata",
        "listing",
        json!({
            "project_id":{"type":"string","minLength":1},
            "function":{"type":"string","minLength":1,"maxLength":32},
            "limit":{"type":"integer","minimum":1,"maximum":20}
        }),
        json!(["project_id", "function"]),
    )
}

#[test]
fn dictionary_projection_preserves_fixture_types_bounds_and_native_identity() {
    let fixture = inert_metadata_descriptor();
    for (mode, word) in [
        (VocabularyMode::Command, "action"),
        (VocabularyMode::Standard, "function"),
    ] {
        let expected = format!("describe_{word}_metadata");
        assert_fixture_projection(&fixture, mode, word, &expected);
        let valid = native_tool("list_projects", "projects", json!({}), json!([]));
        let published = Catalog::with_mode(vec![valid, fixture.clone()], mode).unwrap();
        assert!(published.get(&expected).is_none());
        assert!(published.get(fixture.name.as_ref()).is_none());
    }
}

fn assert_fixture_projection(fixture: &Tool, mode: VocabularyMode, word: &str, expected: &str) {
    let (name, entry) = ToolProjection::new(fixture, mode)
        .unwrap()
        .project(fixture.clone())
        .unwrap();
    let schema = &entry.tool.input_schema;
    let native = &fixture.input_schema["properties"];
    assert_eq!(name, expected);
    assert_eq!(schema["required"], json!(["project_id", word]));
    assert_eq!(schema["properties"][word], native["function"]);
    assert_eq!(schema["properties"]["limit"], native["limit"]);
    assert_eq!(entry.arguments[word], "function");
    assert_eq!(entry.native_name, "describe_function_metadata");
}

#[test]
fn diagnostics_help_exposes_only_public_schema() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    let family = json!({"topic":"help","subject":"action_behavior"});
    let short = fixture_diagnostics_help(&catalog, &family);
    assert_eq!(short["owner"], "ghidra");
    assert_eq!(short["operations"], json!(["get_high_level_behavior_view"]));
    let query = json!({"topic":"help","subject":"action_behavior",
            "operation":"get_high_level_behavior_view"});
    let help = fixture_diagnostics_help(&catalog, &query);
    assert_eq!(
        help["input_schema"]["required"],
        json!(["project_id", "program"])
    );
    assert_eq!(help["operation_id"], "decompile_function");
    assert_fixture_diagnostics_route(&catalog, &query);
}

fn assert_fixture_diagnostics_route(catalog: &Catalog, query: &Value) {
    let diagnostics = catalog.get("diagnostics").unwrap();
    let (route, args) = diagnostics
        .route(query.as_object().unwrap().clone())
        .unwrap();
    assert!(route.is_empty());
    assert_eq!(args["operation"], "get_high_level_behavior_view");
}

#[test]
fn native_decompiler_and_emulator_have_separate_tool_effects() {
    let emulator = fixture_emulator_descriptor();
    let refresh = fixture_refresh_descriptor();
    let catalog = Catalog::new(vec![decompile_tool(), emulator, refresh]).unwrap();
    assert!(catalog.get("action_behavior").is_some());
    assert!(catalog.get("action_emulation").is_some());
    assert!(catalog.get("emulate_function").is_none());
    assert_fixture_tool_effects(&catalog);
}

fn fixture_emulator_descriptor() -> Tool {
    native_tool(
        "emulate_function",
        "emulation",
        json!({
            "project_id":{"type":"string"},"program":{"type":"string"},
            "address":{"type":"string"},"registers":{"anyOf":[{"type":"object"},{"type":"string"}]},
            "memory":{"type":"array"}
        }),
        json!(["project_id", "program", "address", "registers", "memory"]),
    )
}

fn fixture_refresh_descriptor() -> Tool {
    native_tool(
        "force_decompile",
        "function",
        json!({
            "project_id":{"type":"string"},"program":{"type":"string"},
            "address":{"type":"string"}
        }),
        json!(["project_id", "program", "address"]),
    )
}

fn assert_fixture_tool_effects(catalog: &Catalog) {
    let query = json!({"topic":"help","subject":"action_emulation",
            "operation":"emulate_action"});
    let help = fixture_diagnostics_help(catalog, &query);
    assert_eq!(help["effect"], "isolated_emulation");
    assert_eq!(help["operation_id"], "emulate_function");
    assert_fixture_other_tool_effects(catalog);
}

fn assert_fixture_other_tool_effects(catalog: &Catalog) {
    let refresh = json!({"topic":"help","subject":"action_behavior",
            "operation":"refresh_high_level_behavior_view"});
    let help = fixture_diagnostics_help(catalog, &refresh);
    assert_eq!(help["effect"], "cache_refresh");
    let c = json!({"topic":"help","subject":"action_behavior",
            "operation":"get_high_level_behavior_view"});
    assert_eq!(
        catalog
            .local("diagnostics", c.as_object().unwrap())
            .unwrap()
            .unwrap()["effect"],
        "read_only"
    );
}

#[test]
fn native_structure_type_alias_is_not_a_second_public_write() {
    let canonical = fixture_canonical_structure_descriptor();
    let alias = native_tool("modify_struct_field_type", "datatype", json!({}), json!([]));
    let catalog = Catalog::new(vec![canonical, alias]).unwrap();
    assert!(catalog.get("modify_struct_field_type").is_none());
    let entry = catalog.get("type_edit").unwrap();
    let operation = families::operation("modify_struct_field", VocabularyMode::Command);
    let input = json!({"operation":operation,"project_id":"p","program":"a.elf",
            "struct_name":"Header","field_name":"type","new_type":"uint32_t"});
    let (name, args) = entry.route(input.as_object().unwrap().clone()).unwrap();
    assert_eq!(name, "modify_struct_field");
    assert_eq!(args["new_type"], "uint32_t");
    assert!(!args.contains_key("new_name"));
}

fn fixture_canonical_structure_descriptor() -> Tool {
    native_tool(
        "modify_struct_field",
        "datatype",
        json!({
            "project_id":{"type":"string"},"program":{"type":"string"},
            "struct_name":{"type":"string"},"field_name":{"type":"string"},
            "new_type":{"type":"string"},"new_name":{"type":"string"}
        }),
        json!(["project_id", "program", "struct_name"]),
    )
}

#[test]
fn project_diagnostics_explain_and_forward_the_required_id() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    let entry = catalog.get("diagnostics").unwrap();
    let hint = &entry.tool.input_schema["properties"]["project_id"]["description"];
    let topics = [
        "health",
        "connection",
        "version",
        "storage",
        "project_state",
    ];
    for topic in topics {
        assert!(hint.as_str().unwrap().contains(topic));
        let mut args = Arguments::from_iter([("topic".into(), json!(topic))]);
        assert_invalid_project_ids(entry, args.clone());
        args.insert("project_id".into(), json!("ghp_example"));
        let (_, forwarded) = entry.route(args).unwrap();
        assert_eq!(json!(forwarded), json!({"project_id":"ghp_example"}));
    }
}

fn assert_invalid_project_ids(entry: &CatalogEntry, mut args: Arguments) {
    let missing = entry.route(args.clone()).unwrap_err();
    assert!(missing.message.contains("project_id"));
    for id in [json!(" "), json!(7), json!("x".repeat(513))] {
        args.insert("project_id".into(), id);
        let err = entry.route(args.clone()).unwrap_err();
        assert_eq!(err.message, missing.message);
    }
}

#[test]
fn diagnostics_topics_require_scoped_bounded_inputs() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    let invalid = [
        json!({"topic":"run","subject":"list_actions"}),
        json!({"topic":"help","subject":"run_script_inline"}),
        json!({"topic":"search","subject":""}),
        json!({"topic":"search","subject":"action","limit":101}),
        json!({"topic":"capabilities","subject":"list_actions"}),
        json!({"topic":"check","subject":",,,"}),
    ];
    for args in invalid {
        assert!(
            catalog
                .local("diagnostics", args.as_object().unwrap())
                .unwrap()
                .is_err()
        );
    }
}

#[test]
fn required_program_description_never_invites_omission() {
    let tool = native_tool(
        "get_function_signature",
        "listing",
        json!({
            "project_id":{"type":"string"},
            "program":{"type":"string","description":"omit to use the active program"}
        }),
        json!(["project_id", "program"]),
    );
    let catalog = Catalog::new(vec![tool]).unwrap();
    let variant = families::operation("get_function_signature", VocabularyMode::Command);
    let args = json!({"topic":"help","subject":"action_read","operation":variant});
    let help = fixture_diagnostics_help(&catalog, &args);
    let description = help["input_schema"]["properties"]["program"]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("required"));
    assert!(!description.contains("omit"));
}

#[test]
fn optional_program_description_is_not_rewritten() {
    let tool = native_tool(
        "get_function_signature",
        "listing",
        json!({
            "project_id":{"type":"string"},
            "program":{"type":"string","description":"omit to use the active program"}
        }),
        json!(["project_id"]),
    );
    let catalog = Catalog::new(vec![tool]).unwrap();
    let variant = families::operation("get_function_signature", VocabularyMode::Command);
    let args = json!({"topic":"help","subject":"action_read","operation":variant});
    let help = fixture_diagnostics_help(&catalog, &args);
    assert_eq!(
        help["input_schema"]["properties"]["program"]["description"],
        "omit to use the active program"
    );
}

#[test]
fn stale_direct_script_capabilities_are_never_published() {
    let names = [
        "start_script_job",
        "run_ghidra_script",
        "run_script_inline",
        "run_analysis_script",
        "run_analysis_script_inline",
    ];
    let tools = names
        .iter()
        .map(|name| native_tool(name, "jobs", json!({}), json!([])))
        .collect();
    let catalog = Catalog::new(tools).unwrap();
    assert_eq!(catalog.tools().len(), 3);
    assert!(catalog.get("start_managed_script_job").is_some());
    for name in names {
        assert!(catalog.get(name).is_none());
    }
}

#[test]
fn both_vocabulary_modes_share_native_operation_ids_without_double_publication() {
    let mut native = vec![decompile_tool()];
    native.extend(call_link_tools());
    let command = Catalog::with_mode(native.clone(), VocabularyMode::Command).unwrap();
    let standard = Catalog::with_mode(native, VocabularyMode::Standard).unwrap();
    assert!(command.get("action_behavior").is_some());
    assert!(command.get("function_behavior").is_none());
    assert!(standard.get("function_behavior").is_some());
    assert!(standard.get("action_behavior").is_none());
    assert_eq!(command.tools().len(), standard.tools().len());
    assert!(
        standard
            .get("function_behavior")
            .unwrap()
            .variants
            .is_some()
    );
    assert_standard_fixture_route(&standard);
}

fn assert_standard_fixture_route(standard: &Catalog) {
    let entry = standard.get("query_function_calls").unwrap();
    let args = json!({"project_id":"p","program":"a.elf","direction":"outbound",
            "function":"0x1000"});
    let (name, routed) = entry.route(args.as_object().unwrap().clone()).unwrap();
    assert_eq!(name, "get_function_callees");
    assert_eq!(routed["name"], "0x1000");
}

#[test]
fn standard_mode_preserves_user_bytes_and_native_results() {
    let data = json!({"function_name":"f", "decompiled_code":"const char *function = \"action\";",
            "data":{"function":"unaltered","action":"also unaltered"}});
    assert_eq!(
        adapt_result_for(data.clone(), VocabularyMode::Standard).unwrap(),
        data
    );
    let converted = adapt_result_for(data, VocabularyMode::Command).unwrap();
    assert_eq!(converted["action_name"], "f");
    assert_eq!(converted["behavior"], "const char *function = \"action\";");
    assert_eq!(converted["data"]["action"], "also unaltered");
}

#[test]
fn unreviewed_native_methods_are_never_auto_published() {
    let known = decompile_tool();
    let extra = native_tool(
        "new_unreviewed_native_method",
        "analysis",
        json!({}),
        json!([]),
    );
    let catalog = Catalog::new(vec![known, extra]).unwrap();
    assert!(catalog.get("new_unreviewed_native_method").is_none());
    assert!(catalog.get("action_behavior").is_some());
    assert_eq!(catalog.tools().len(), 3);
}

#[test]
fn partial_function_query_catalog_is_rejected_without_legacy_fallback() {
    let a = native_tool("list_functions", "function", json!({}), json!([]));
    let b = native_tool("search_functions", "function", json!({}), json!([]));
    assert!(Catalog::new(vec![a, b]).is_err());
}

#[test]
fn private_script_catalog_is_not_healthy() {
    let retired = native_tool("run_script_inline", "jobs", json!({}), json!([]));
    assert!(Catalog::new(vec![retired]).is_err());
}
