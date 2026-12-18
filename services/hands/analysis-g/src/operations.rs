//! Explicit, reviewed native capability registry for the public Analyzer-G facade.
//! IDs are stable native Ghidra operation identities; the vocabulary is a projection.
//! The list is deliberately source-controlled, never inferred from new upstream tools.

const KNOWN_NATIVE_IDS: &str = include_str!("native-operations.txt");

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    ReadOnly,
    NativePolicy,
}

impl Effect {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::NativePolicy => "native_policy_required",
        }
    }
}

#[derive(Clone, Copy)]
pub struct NativeOperation {
    /// Stable internal identifier, independent of the public terminology.
    pub id: &'static str,
    /// Conservative advisory classification: native Ghidra still authorizes each call.
    pub effect: Effect,
}

/// Read-only inventory of known Ghidra capabilities; NOT a public allowlist.
/// A known name alone never authorizes tools/list exposure or invocation.
pub fn known(name: &str) -> Option<NativeOperation> {
    let id = KNOWN_NATIVE_IDS
        .lines()
        .find(|candidate| *candidate == name)?;
    Some(NativeOperation {
        id,
        effect: effect(id),
    })
}

fn effect(id: &str) -> Effect {
    match id {
        "health"
        | "check_connection"
        | "get_version"
        | "get_storage_info"
        | "list_projects"
        | "list_project_files"
        | "get_project_info"
        | "project_session_info"
        | "list_open_programs"
        | "job_status"
        | "job_read"
        | "job_list"
        | "get_current_program_info"
        | "analysis_status" => Effect::ReadOnly,
        _ => Effect::NativePolicy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_inventory_is_unique_and_not_a_public_allowlist() {
        let names: Vec<_> = KNOWN_NATIVE_IDS.lines().collect();
        let unique: std::collections::BTreeSet<_> = names.iter().copied().collect();
        assert_eq!(names.len(), unique.len());
        assert!(names.iter().all(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        }));
        assert!(known("start_project_analysis_job").is_some());
        assert!(known("made_up_native_mutation").is_none());
    }
}
