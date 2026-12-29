mod diagnostics;
use super::*;
use rmcp::model::MetaObject;

pub(crate) fn native_tool(name: &str, group: &str, properties: Value, required: Value) -> Tool {
    let schema = json!({
        "type":"object", "properties":properties,
        "required":required, "additionalProperties":false
    });
    let mut tool = Tool::new(
        name.to_owned(),
        "Native Ghidra operation",
        schema.as_object().unwrap().clone(),
    );
    let mut meta = MetaObject::new();
    meta.0
        .insert("briareus".into(), json!({"native_group":group}));
    tool.meta = Some(meta);
    tool
}

fn decompile_tool() -> Tool {
    native_tool(
        "decompile_function",
        "function",
        json!({
            "address":{"type":"string","default":""},
            "functions":{"type":"string","default":""},
            "program":{"type":"string"},
            "project_id":{"type":"string"},
            "timeout":{"type":"integer","default":60}
        }),
        json!(["project_id", "program"]),
    )
}

fn callers_tool() -> Tool {
    native_tool(
        "get_function_callers",
        "function",
        json!({
            "name":{"type":"string"}, "address":{"type":"string"},
            "project_id":{"type":"string"}, "program":{"type":"string"}
        }),
        json!(["project_id", "program"]),
    )
}

fn call_link_tools() -> Vec<Tool> {
    vec![
        callers_tool(),
        native_tool(
            "get_function_callees",
            "function",
            json!({
                "name":{"type":"string"}, "address":{"type":"string"},
                "project_id":{"type":"string"}, "program":{"type":"string"}
            }),
            json!(["project_id", "program"]),
        ),
    ]
}

#[test]
fn public_decompile_schema_preserves_required_arguments_and_defaults() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    let entry = catalog.get("action_behavior").unwrap();
    assert_required_decompile_schema(entry);
    let args = json!({"topic":"help","subject":"action_behavior",
            "operation":"get_high_level_behavior_view"});
    let help = fixture_diagnostics_help(&catalog, &args);
    assert_eq!(help["input_schema"]["properties"]["timeout"]["default"], 60);
    assert_eq!(
        help["input_schema"]["required"],
        json!(["project_id", "program"])
    );
    assert!(catalog.get("decompile_function").is_none());
}

fn fixture_diagnostics_help(catalog: &Catalog, args: &Value) -> Value {
    catalog
        .local("diagnostics", args.as_object().unwrap())
        .unwrap()
        .unwrap()
}

fn assert_required_decompile_schema(entry: &CatalogEntry) {
    assert_eq!(
        entry.tool.input_schema["required"],
        json!(["operation", "program", "project_id"])
    );
    assert!(
        entry.tool.input_schema["properties"]["operation"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("get_high_level_behavior_view"))
    );
}

#[test]
fn projected_arguments_recover_exact_native_parameters() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    let entry = catalog.get("action_behavior").unwrap();
    let public = json!({"operation":"get_high_level_behavior_view",
            "project_id":"ghp_example","program":"sample","actions":"one,two","timeout":30});
    let (name, args) = entry.route(public.as_object().unwrap().clone()).unwrap();
    assert_eq!(name, "decompile_function");
    assert_eq!(args["functions"], "one,two");
    assert_eq!(args["timeout"], 30);
    assert!(
        entry
            .route(
                json!({"operation":"decompile_function","functions":"f"})
                    .as_object()
                    .unwrap()
                    .clone()
            )
            .is_err()
    );
}

#[test]
fn mandatory_program_is_enforced_before_native_argument_translation() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    let entry = catalog.get("action_behavior").unwrap();
    for args in [
        json!({"operation":"get_high_level_behavior_view","project_id":"p","actions":"one"}),
        json!({"operation":"get_high_level_behavior_view","project_id":"p","program":"","actions":"one"}),
        json!({"operation":"get_high_level_behavior_view","program":"main.elf","actions":"one"}),
    ] {
        assert!(entry.route(args.as_object().unwrap().clone()).is_err());
    }
    let valid = json!({"operation":"get_high_level_behavior_view",
            "project_id":"p","program":"main.elf","actions":"one"});
    assert!(entry.route(valid.as_object().unwrap().clone()).is_ok());
}

#[test]
fn opaque_program_payloads_are_never_translated() {
    let native = json!({"functions":[{
        "function_name":"f", "decompiled_code":"int function(void) { return 1; }",
        "data":{"function":"literal"}
    }]});
    let public = json!({"actions":[{
        "action_name":"f", "behavior":"int function(void) { return 1; }",
        "data":{"function":"literal"}
    }]});
    assert_eq!(adapt_result(native).unwrap(), public);
    assert!(adapt_result(json!({"function":"a","action":"b"})).is_err());
}

#[test]
fn collapsed_selector_rejects_missing_or_legacy_address_argument() {
    let catalog = Catalog::new(call_link_tools()).unwrap();
    let entry = catalog.get("query_action_links").unwrap();
    assert!(
        entry.tool.input_schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("action"))
    );
    assert_legacy_selector_rejected(entry);
    assert!(entry.route(json!({}).as_object().unwrap().clone()).is_err());
}

type LinkSelectorCase = (VocabularyMode, &'static str, &'static str, &'static str);
const LINK_SELECTOR_CASES: [LinkSelectorCase; 2] = [
    (
        VocabularyMode::Command,
        "query_action_links",
        "action",
        "function",
    ),
    (
        VocabularyMode::Standard,
        "query_function_calls",
        "function",
        "action",
    ),
];

#[test]
fn current_link_route_rejects_the_other_modes_selector() {
    for (mode, name, accepted, retired) in LINK_SELECTOR_CASES {
        let catalog = Catalog::with_mode(call_link_tools(), mode).unwrap();
        let entry = catalog.get(name).unwrap();
        let scope = json!({"project_id":"alpha","program":"a.elf","direction":"inbound"});
        let mut args = scope.as_object().unwrap().clone();
        args.insert(retired.into(), json!("main"));
        assert!(entry.route(args.clone()).is_err());
        args.remove(retired);
        args.insert(accepted.into(), json!("main"));
        assert!(entry.route(args).is_ok());
    }
}

fn assert_legacy_selector_rejected(entry: &CatalogEntry) {
    assert!(
        entry
            .route(
                json!({"address":"0010","direction":"inbound"})
                    .as_object()
                    .unwrap()
                    .clone()
            )
            .is_err()
    );
}

#[test]
fn collapsed_selector_recovers_native_name_and_group() {
    let catalog = Catalog::new(call_link_tools()).unwrap();
    let entry = catalog.get("query_action_links").unwrap();
    let args = json!({"action":"0010","direction":"inbound",
            "project_id":"alpha","program":"a.elf"});
    let (native, routed) = entry.route(args.as_object().unwrap().clone()).unwrap();
    assert_eq!(native, "get_function_callers");
    assert_eq!(routed["name"], "0010");
    assert_eq!(catalog.groups()["groups"][0]["group"], "actions");
}

#[test]
fn duplicate_tools_or_invalid_identifiers_fail_catalog_admission() {
    let tool = callers_tool();
    assert!(Catalog::new(vec![tool.clone(), tool]).is_err());
    assert!(Catalog::new(vec![]).is_err());
    assert!(
        Catalog::new(vec![native_tool(
            "bad/name",
            "function",
            json!({}),
            json!([])
        )])
        .is_err()
    );
}

#[test]
fn unknown_required_property_never_creates_a_broken_public_contract() {
    let tool = native_tool(
        "get_function_callers",
        "function",
        json!({"name":{"type":"string"}}),
        json!(["not_in_schema"]),
    );
    assert!(Catalog::new(vec![tool]).is_err());
}

fn recovery_catalog() -> Catalog {
    Catalog::new(vec![native_tool(
        "recover_call_site",
        "analysis",
        json!({
            "project_id":{"type":"string"}, "program":{"type":"string"},
            "call_site":{"type":"string"}, "caller_entry":{"type":"string"},
            "repair_start":{"type":"string"}, "dry_run":{"type":"boolean","default":true}
        }),
        json!(["project_id", "program", "call_site", "caller_entry"]),
    )])
    .unwrap()
}

#[test]
fn targeted_recovery_routes_only_the_selected_call_site() {
    let catalog = recovery_catalog();
    let entry = catalog.get("action_quality_write").unwrap();
    let mut args = json!({"operation":"recover_call_site", "project_id":"ghp_example",
            "program":"sample", "call_site":"1012", "caller_entry":"1000",
            "repair_start":"1008", "dry_run":true});
    let (name, routed) = entry.route(args.as_object().unwrap().clone()).unwrap();
    assert_eq!(name, "recover_call_site");
    args.as_object_mut().unwrap().remove("operation");
    assert_eq!(Value::Object(routed), args);
}

#[test]
fn targeted_recovery_requires_caller_entry() {
    let catalog = recovery_catalog();
    let entry = catalog.get("action_quality_write").unwrap();
    let mut args = json!({"operation":"recover_call_site", "project_id":"ghp_example",
            "program":"sample", "call_site":"1012", "caller_entry":"1000",
            "repair_start":"1008", "dry_run":true});
    args["operation"] = json!("recover_call_site");
    args.as_object_mut().unwrap().remove("caller_entry");
    assert!(entry.route(args.as_object().unwrap().clone()).is_err());
}

#[test]
fn disassembly_and_call_site_repair_are_never_advertised_as_reads() {
    for name in ["disassemble_bytes", "recover_call_site"] {
        assert_eq!(semantic_effect(name), "native_policy_required");
    }
    assert_eq!(semantic_effect("disassemble_function"), "read_only");
}

#[test]
fn read_only_catalog_discovery_remains_explicit_and_bounded() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    for topic in ["vocabulary", "capabilities"] {
        let args = json!({"topic":topic});
        let result = catalog
            .local("diagnostics", args.as_object().unwrap())
            .unwrap();
        assert!(result.is_ok());
    }
    for name in [
        "list_tool_groups",
        "get_analysis_vocabulary",
        "unrecognized",
    ] {
        assert!(catalog.local(name, &Arguments::new()).is_none());
    }
}

#[test]
fn catalog_tool_check_reports_present_and_absent_public_names() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    let arguments = json!({"topic":"check","subject":"action_behavior,unknown"});
    let result = catalog
        .local("diagnostics", arguments.as_object().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(result["summary"], "1/2 callable");
}

#[test]
fn catalog_tool_check_summary_counts_unique_public_names() {
    let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
    let known = catalog
        .tools()
        .into_iter()
        .find(|tool| !matches!(tool.name.as_ref(), "diagnostics" | help::TOOL))
        .unwrap()
        .name
        .to_string();
    let arguments = json!({"topic":"check","subject":format!("{known},{known},unknown")});
    let result = catalog
        .local("diagnostics", arguments.as_object().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(result["summary"], "1/2 callable");
    assert_eq!(result["results"].as_object().unwrap().len(), 2);
}

#[test]
fn diagnostics_replaces_only_the_eager_discovery_surface() {
    let names = [
        "search_tools",
        "check_tools",
        "list_tool_groups",
        "load_tool_group",
        "mcp_schema",
    ];
    let mut tools = vec![decompile_tool()];
    for name in names {
        tools.push(native_tool(name, "utility", json!({}), json!([])));
    }
    let catalog = Catalog::new(tools).unwrap();
    assert_eq!(catalog.tools().len(), 3);
    assert!(catalog.get("diagnostics").is_some());
    for name in names {
        assert!(catalog.get(name).is_none());
    }
}

#[test]
fn diagnostics_help_rejects_retired_native_schema() {
    let native = native_tool("mcp_schema", "utility", json!({}), json!([]));
    let catalog = Catalog::new(vec![decompile_tool(), native]).unwrap();
    let query = json!({"topic":"help","subject":"mcp_schema"});
    let args = query.as_object().unwrap();
    let outcome = catalog.local("diagnostics", args);
    assert!(matches!(outcome, Some(Err(_))));
}

#[test]
fn semantic_calls_preserve_ghidra_schema_and_payload_in_both_vocabularies() {
    for (native, command, effect) in [
        (READ, "read_action_evidence", "read_only"),
        (WRITE, "annotate_action", "native_policy_required"),
        (STATS, STATS, "read_only"),
        (BATCH, "batch_annotate_actions", "native_policy_required"),
    ] {
        check_vocabulary(native, command, effect);
    }
}

fn check_vocabulary(native: &str, command: &str, effect: &str) {
    let properties = json!({"future":{"type":"object"}});
    let tool = native_tool(native, "documentation", properties, json!([]));
    let args = Arguments::from_iter([("future".into(), json!({"function_name":"KeepMe"}))]);
    for (mode, public) in [
        (VocabularyMode::Command, command),
        (VocabularyMode::Standard, native),
    ] {
        let catalog = Catalog::with_mode(vec![tool.clone()], mode).unwrap();
        let entry = catalog.get(public).unwrap();
        assert_eq!(entry.tool.input_schema, tool.input_schema);
        assert_eq!(
            entry.route(args.clone()).unwrap(),
            (native.to_owned(), args.clone())
        );
        assert_eq!(catalog.help_for(public, None).unwrap()["effect"], effect);
    }
}

#[test]
fn raw_transport_never_creates_semantic_capabilities() {
    let mut tools = vec![decompile_tool()];
    let private = [
        "project_function_snapshot",
        "batch_function_annotations",
        "read_function_annotations",
    ];
    let legacy = [
        "get_function_documentation",
        "apply_function_documentation",
        "save_program",
    ];
    for name in private.into_iter().chain(legacy) {
        tools.push(native_tool(name, "documentation", json!({}), json!([])));
    }
    let catalog = Catalog::new(tools).unwrap();
    assert_hidden(&catalog, private);
}
fn assert_hidden(catalog: &Catalog, private: [&str; 3]) {
    let semantic = [
        "read_action_evidence",
        "annotate_action",
        "batch_annotate_actions",
        STATS,
    ];
    for hidden in private.into_iter().chain(semantic) {
        assert!(catalog.get(hidden).is_none());
    }
}
