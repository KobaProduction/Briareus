//! Stable public vocabulary of Analyzer-G, independent of the native engine.
//! This projects the current native vocabulary; it does not define executable operations.

/// A process-owned vocabulary projection. Changing terminology never changes native IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VocabularyMode {
    Command,
    Standard,
}

impl VocabularyMode {
    pub fn from_setting(value: &str) -> Result<Self, &'static str> {
        match value {
            "command" => Ok(Self::Command),
            "standard" => Ok(Self::Standard),
            _ => Err("Analyzer-G vocabulary must be command or standard"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Standard => "standard",
        }
    }
}
const ANALYSIS_TOOL_NAME_ALIASES: &[(&str, &str)] = &[
    ("disassemble_bytes", "inspect_low_level_region"),
    ("force_decompile", "refresh_high_level_behavior_view"),
    ("get_assembly_context", "get_low_level_context"),
    ("get_function_pcode", "get_action_ir"),
    ("detect_malware_behaviors", "detect_behavior_patterns"),
    ("exit_ghidra", "stop_analysis_runtime"),
    ("read_memory", "read_program_data"),
    ("inspect_memory_content", "inspect_program_data"),
    ("create_memory_block", "create_data_block"),
    ("add_memory_reference", "add_data_relationship"),
    ("remove_reference", "remove_link"),
    ("get_address_spaces", "get_data_spaces"),
    ("list_segments", "list_data_regions"),
    ("search_instructions", "search_low_level_operations"),
    ("server_connect", "connect_repository_service"),
    ("server_disconnect", "disconnect_repository_service"),
    ("get_function_callers", "get_inbound_action_links"),
    ("get_function_callees", "get_outbound_action_links"),
    ("get_function_call_graph", "get_action_route_map"),
    ("decompile_function", "get_high_level_behavior_view"),
    ("disassemble_function", "get_low_level_action_view"),
    ("rename_function", "set_action_name"),
    ("analyze_function_complete", "inspect_action"),
    (
        "analyze_function_completeness",
        "measure_action_documentation",
    ),
    ("open_program", "open_project_program"),
    ("load_program_from_project", "load_project_program"),
    ("list_open_programs", "list_active_programs"),
    ("run_analysis", "refresh_program_behavior"),
    ("reanalyze", "rebuild_program_behavior"),
    ("list_data_items", "list_defined_data"),
    ("set_comment", "set_annotation"),
    (
        "list_calling_conventions",
        "list_action_calling_conventions",
    ),
];
const ANALYSIS_TOOL_PHRASES: &[(&str, &str)] = &[
    ("analyze_call_graph", "analyze_link_map"),
    ("function_callers", "inbound_actions"),
    ("function_callees", "outbound_actions"),
    ("call_graph", "link_map"),
    ("cross_references", "links"),
    ("cross_reference", "link"),
];
const ANALYSIS_TOOL_TOKENS: &[(&str, &str)] = &[
    ("ghidra", "analysis"),
    ("decompile", "inspect"),
    ("decompiler", "behavior"),
    ("disassemble", "analyze"),
    ("disassembly", "low_level"),
    ("assembly", "low_level"),
    ("pcode", "ir"),
    ("opcode", "operation"),
    ("malware", "behavior"),
    ("binary", "program"),
    ("memory", "data"),
    ("instructions", "operations"),
    ("instruction", "operation"),
    ("functions", "actions"),
    ("function", "action"),
    ("callers", "inbound_actions"),
    ("caller", "inbound_action"),
    ("callees", "outbound_actions"),
    ("callee", "outbound_action"),
    ("xrefs", "links"),
    ("xref", "link"),
];
const ARGUMENT_ALIASES: &[(&str, &str)] = &[
    ("function", "action"),
    ("function_name", "action_name"),
    ("function_address", "action_address"),
    ("function_names", "action_names"),
    ("start_function", "start_action"),
    ("end_function", "end_action"),
    ("source_function", "source_action"),
    ("target_function", "target_action"),
    ("caller", "inbound_action"),
    ("callers", "inbound_actions"),
    ("callee", "outbound_action"),
    ("callees", "outbound_actions"),
    ("include_callers", "include_inbound_actions"),
    ("include_callees", "include_outbound_actions"),
    ("include_disasm", "include_low_level_view"),
    ("decompiler_comments", "behavior_annotations"),
    ("disassembly_comments", "low_level_annotations"),
    ("disassemble_first", "analyze_low_level_first"),
    ("include_assembly_patterns", "include_low_level_patterns"),
    ("context_instructions", "context_operations"),
    ("gzf_path", "package_path"),
    ("gar_path", "archive_path"),
];
const ARGUMENT_TOKENS: &[(&str, &str)] = &[
    ("ghidra", "analysis"),
    ("binary", "program"),
    ("memory", "data"),
    ("assembly", "low_level"),
    ("disassembly", "low_level_view"),
    ("disassemble", "analyze_low_level"),
    ("decompiler", "behavior"),
    ("decompile", "behavior"),
    ("pcode", "ir"),
    ("opcode", "operation"),
    ("malware", "behavior"),
    ("instructions", "operations"),
    ("instruction", "operation"),
    ("functions", "actions"),
    ("function", "action"),
    ("xrefs", "links"),
    ("xref", "link"),
    ("thunks", "forwarders"),
    ("thunk", "forwarder"),
];
const RESULT_KEY_ALIASES: &[(&str, &str)] = &[
    ("function", "action"),
    ("functions", "actions"),
    ("function_name", "action_name"),
    ("function_address", "action_address"),
    ("caller", "inbound_action"),
    ("callers", "inbound_actions"),
    ("callee", "outbound_action"),
    ("callees", "outbound_actions"),
    ("xrefs", "links"),
    ("xref_count", "link_count"),
    ("cross_references", "links"),
    ("cross_reference", "link"),
    ("decompiled", "behavior"),
    ("decompiled_code", "behavior"),
    ("disassembly", "low_level_view"),
    ("instructions", "low_level_operations"),
    ("instruction", "operation"),
    ("isThunk", "is_forwarder"),
    ("isExternal", "is_external"),
    ("pcode", "ir"),
    ("high_pcode", "high_ir"),
    ("low_pcode", "low_ir"),
    ("opcode", "operation"),
    ("ghidra_version", "runtime_version"),
];
const GROUP_ALIASES: &[(&str, &str)] = &[
    ("function", "actions"),
    ("xref", "links"),
    ("malware", "behavior patterns"),
    ("headless", "project runtime"),
    ("server", "repository"),
    ("getter", "context"),
    ("comment", "annotations"),
];
const TOOL_ARGUMENT_ALIASES: &[(&str, &str, &str)] = &[
    ("get_function_callees", "name", "action"),
    ("get_function_callers", "name", "action"),
    ("get_function_call_graph", "name", "action"),
    ("get_function_xrefs", "name", "action"),
    ("analyze_function_complete", "name", "action"),
    ("decompile_function", "address", "action"),
    ("decompile_function", "functions", "actions"),
    ("disassemble_function", "address", "action"),
    ("get_function_by_address", "address", "action"),
    ("audit_globals_in_function", "address", "action"),
    ("force_decompile", "address", "action"),
    ("get_comment", "address", "action"),
    (
        "disassemble_bytes",
        "include_instructions",
        "include_low_level_operations",
    ),
];

fn alias<'a>(table: &[(&str, &'a str)], value: &str) -> Option<&'a str> {
    table
        .iter()
        .find(|(key, _)| *key == value)
        .map(|(_, value)| *value)
}

fn tokens(value: &str, table: &[(&str, &str)]) -> String {
    value
        .split('_')
        .map(|part| alias(table, part).unwrap_or(part))
        .collect::<Vec<_>>()
        .join("_")
}

/// Stable operation ID is the native name; only the public surface is selected.
pub fn tool_name_for(mode: VocabularyMode, native: &str) -> String {
    match mode {
        VocabularyMode::Command => tool_name(native),
        VocabularyMode::Standard => native.to_owned(),
    }
}

pub fn tool_name(native: &str) -> String {
    if let Some(name) = alias(ANALYSIS_TOOL_NAME_ALIASES, native) {
        return name.into();
    }
    let mut name = native.to_owned();
    for (from, to) in ANALYSIS_TOOL_PHRASES {
        name = name.replace(from, to);
    }
    tokens(&name, ANALYSIS_TOOL_TOKENS)
}

pub fn argument_name_for(mode: VocabularyMode, tool: &str, native: &str) -> String {
    match mode {
        VocabularyMode::Command => argument_name(tool, native),
        VocabularyMode::Standard if collapsed_selector(tool) && native == "name" => {
            "function".into()
        }
        VocabularyMode::Standard => native.to_owned(),
    }
}

pub fn argument_name(tool: &str, native: &str) -> String {
    if let Some((_, _, name)) = TOOL_ARGUMENT_ALIASES
        .iter()
        .find(|(operation, argument, _)| *operation == tool && *argument == native)
    {
        return (*name).into();
    }
    alias(ARGUMENT_ALIASES, native)
        .map(str::to_owned)
        .unwrap_or_else(|| tokens(native, ARGUMENT_TOKENS))
}

pub fn collapsed_selector(tool: &str) -> bool {
    matches!(
        tool,
        "get_function_callers"
            | "get_function_callees"
            | "get_function_call_graph"
            | "get_function_xrefs"
    )
}

pub fn result_key_for(mode: VocabularyMode, key: &str) -> String {
    match mode {
        VocabularyMode::Command => result_key(key),
        VocabularyMode::Standard => key.to_owned(),
    }
}

pub fn result_key(key: &str) -> String {
    alias(RESULT_KEY_ALIASES, key)
        .map(str::to_owned)
        .unwrap_or_else(|| tokens(key, ANALYSIS_TOOL_TOKENS))
}

pub fn group_name_for(mode: VocabularyMode, group: &str) -> String {
    match mode {
        VocabularyMode::Command => group_name(group),
        VocabularyMode::Standard => group.to_owned(),
    }
}

pub fn group_name(group: &str) -> String {
    alias(GROUP_ALIASES, group).unwrap_or(group).into()
}

const PUBLIC_TERMS: &[(&str, &str)] = &[
    (
        "action",
        "A named behavior unit that can be addressed and inspected.",
    ),
    ("actions", "A collection of behavior units."),
    (
        "inbound_action",
        "An action that links into the selected action.",
    ),
    (
        "outbound_action",
        "An action reached from the selected action.",
    ),
    (
        "link",
        "A relationship between locations, data, or actions.",
    ),
    (
        "link_map",
        "A graph of inbound and outbound action relationships.",
    ),
    (
        "behavior",
        "A high-level behavioral representation of an action.",
    ),
    (
        "low_level_view",
        "An ordered view of low-level operations for an action or data region.",
    ),
    (
        "low_level_operation",
        "One decoded operation in a low-level view.",
    ),
    (
        "ir",
        "An intermediate representation used for value-flow and behavior inspection.",
    ),
    ("program", "A loaded analysis target within a project."),
    (
        "project",
        "A persistent analysis workspace containing programs and metadata.",
    ),
    (
        "data_region",
        "A bounded region of program data addressed within a program.",
    ),
    ("data_link", "A relationship between data locations."),
    (
        "action_route",
        "A connected path through action links and transitions.",
    ),
    (
        "annotation",
        "A semantic note attached to an action, operation, or data location.",
    ),
    ("data_space", "A named address space used by a program."),
    (
        "forwarder",
        "A small action whose primary behavior is forwarding control to another action.",
    ),
    (
        "behavior_annotation",
        "A semantic annotation attached to a behavior view.",
    ),
    (
        "low_level_annotation",
        "An annotation attached to a low-level operation view.",
    ),
];

const STANDARD_TERMS: &[(&str, &str)] = &[
    (
        "function",
        "A named function that can be inspected and documented.",
    ),
    ("functions", "A collection of functions."),
    (
        "caller",
        "A function referencing or calling the selected function.",
    ),
    (
        "callee",
        "A function reached by a call from the selected function.",
    ),
    (
        "reference",
        "A reference between program addresses, data, or functions.",
    ),
    (
        "call_graph",
        "A graph of incoming and outgoing function call relationships.",
    ),
    (
        "decompilation",
        "A high-level decompiler representation of a function.",
    ),
    ("disassembly", "A decoded low-level view of instructions."),
    ("instruction", "One decoded low-level instruction."),
    (
        "pcode",
        "An intermediate representation for data-flow inspection.",
    ),
    ("program", "An analysis target inside a project."),
    (
        "project",
        "A persistent workspace containing programs and metadata.",
    ),
    ("memory_region", "A bounded program memory region."),
    ("data_reference", "A reference between data locations."),
    (
        "control_flow",
        "A directed path through control-flow relationships.",
    ),
    (
        "comment",
        "A note on a function, instruction, or data location.",
    ),
    ("address_space", "A named address space within a program."),
    ("thunk", "A forwarding function or wrapper."),
    (
        "decompiler_comment",
        "A comment associated with decompiled code.",
    ),
    (
        "disassembly_comment",
        "A comment associated with an instruction.",
    ),
];

pub fn vocabulary_for(mode: VocabularyMode) -> serde_json::Value {
    let source = match mode {
        VocabularyMode::Command => PUBLIC_TERMS,
        VocabularyMode::Standard => STANDARD_TERMS,
    };
    serde_json::Value::Object(
        source
            .iter()
            .map(|(name, meaning)| ((*name).into(), (*meaning).into()))
            .collect(),
    )
}

/// Established public terminology; native engine data are not rewritten.
pub fn vocabulary() -> serde_json::Value {
    serde_json::Value::Object(
        PUBLIC_TERMS
            .iter()
            .map(|(name, meaning)| ((*name).into(), (*meaning).into()))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_vocabulary_preserves_distinct_stable_definitions() {
        let terms: std::collections::BTreeSet<_> =
            PUBLIC_TERMS.iter().map(|(name, _)| *name).collect();
        assert_eq!(terms.len(), PUBLIC_TERMS.len());
        let published = vocabulary();
        assert_eq!(published.as_object().unwrap().len(), PUBLIC_TERMS.len());
        assert_eq!(published["actions"], "A collection of behavior units.");
        assert_eq!(
            published["behavior"],
            "A high-level behavioral representation of an action."
        );
    }

    #[test]
    fn scripts_use_managed_job_names_without_synchronous_aliases() {
        for name in [
            "start_script_job",
            "start_stored_script_job",
            "start_behavior_job",
        ] {
            assert_eq!(tool_name(name), name);
        }
        assert!(ANALYSIS_TOOL_NAME_ALIASES.iter().all(|(native, public)| {
            !matches!(*native, "run_ghidra_script" | "run_script_inline")
                && !matches!(
                    *public,
                    "run_analysis_script" | "run_analysis_script_inline"
                )
        }));
    }

    #[test]
    fn native_pcode_and_decompile_have_compact_semantic_command_names() {
        assert_eq!(
            tool_name_for(VocabularyMode::Command, "decompile_function"),
            "get_high_level_behavior_view"
        );
        assert_eq!(
            tool_name_for(VocabularyMode::Standard, "decompile_function"),
            "decompile_function"
        );
        assert_eq!(
            tool_name_for(VocabularyMode::Command, "get_function_pcode"),
            "get_action_ir"
        );
        assert_eq!(
            tool_name_for(VocabularyMode::Standard, "get_function_pcode"),
            "get_function_pcode"
        );
    }
}
