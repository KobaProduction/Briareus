use super::*;
use crate::{bulk, confidence};

fn compatible(native: &NativeTool, selector: &str) -> bool {
    let param = |name: &str, source: &str| {
        native
            .params
            .iter()
            .any(|p| p.name == name && p.kind == "string" && p.source == source)
    };
    native.category == "documentation"
        && native.method == "POST"
        && native.params.len() == 2
        && param(selector, "query")
        && param("json_body", "body")
}

pub(super) fn capture(
    schema: &NativeSchema,
    private: &mut BTreeMap<String, NativeTool>,
) -> Result<(), EngineError> {
    for native in &schema.tools {
        let selector = match native.path.as_str() {
            bulk::STATS => "program_tree",
            bulk::READ | bulk::BATCH => "program",
            _ => continue,
        };
        if !compatible(native, selector) {
            continue;
        }
        if private
            .insert(native.path.clone(), native.clone())
            .is_some()
        {
            return Err(EngineError::InvalidResponse);
        }
    }
    Ok(())
}

fn guarded_batch(native: &NativeTool) -> bool {
    ["expected_applied", "expected_attempted", "trace_proof"]
        .iter()
        .all(|feature| native.description.contains(feature))
}

fn capabilities(
    entries: &BTreeMap<String, Entry>,
    private: &BTreeMap<String, NativeTool>,
) -> [(bool, Tool); 4] {
    let read = entries.contains_key("get_function_documentation");
    let write = read
        && entries.contains_key("apply_function_documentation")
        && private.get(bulk::BATCH).is_some_and(guarded_batch);
    let stats = private
        .get(bulk::STATS)
        .is_some_and(|t| t.description.contains("part"));
    let batch =
        write && stats && private.contains_key(bulk::READ) && entries.contains_key("save_program");
    [
        (read, confidence::read_tool()),
        (write, confidence::write_tool()),
        (stats, bulk::statistics_tool()),
        (batch, bulk::batch_tool()),
    ]
}
pub(super) fn publish(
    entries: &mut BTreeMap<String, Entry>,
    private: &BTreeMap<String, NativeTool>,
) -> Result<(), EngineError> {
    for (enabled, tool) in capabilities(entries, private) {
        let name = tool.name.to_string();
        if entries.contains_key(&name) {
            return Err(EngineError::InvalidResponse);
        }
        if enabled {
            entries.insert(
                name,
                Entry {
                    tool,
                    group: "documentation".into(),
                    target: Target::Evidence,
                },
            );
        }
    }
    Ok(())
}

impl Catalog {
    pub(crate) fn private_annotation(&self, path: &str) -> Result<&NativeTool, EngineError> {
        if !matches!(path, bulk::READ | bulk::STATS | bulk::BATCH) {
            return Err(EngineError::InvalidResponse);
        }
        self.1.get(path).ok_or(EngineError::InvalidResponse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn descriptor(path: &str) -> NativeTool {
        let selector = if path == bulk::STATS {
            "program_tree"
        } else {
            "program"
        };
        serde_json::from_value(
            json!({"path":path,"method":"POST","category":"documentation",
            "description":"part expected_applied expected_attempted trace_proof",
            "params":[{"name":selector,"type":"string","source":"query"},
                {"name":"json_body","type":"string","source":"body"}]}),
        )
        .unwrap()
    }
    fn schema() -> NativeSchema {
        NativeSchema {
            tools: [
                bulk::STATS,
                bulk::READ,
                bulk::BATCH,
                "/apply_function_documentation",
                "/get_function_documentation",
                "/save_program",
            ]
            .map(descriptor)
            .to_vec(),
        }
    }

    #[test]
    fn public_semantics_use_only_private_native_descriptors() {
        let catalog = Catalog::from_schema(schema()).unwrap();
        for path in [bulk::STATS, bulk::READ, bulk::BATCH] {
            assert!(catalog.get(path.trim_start_matches('/')).is_none());
            assert!(catalog.private_annotation(path).is_ok());
        }
        for name in [
            bulk::STATS_TOOL,
            bulk::BATCH_TOOL,
            confidence::READ_ROUTE,
            confidence::WRITE_ROUTE,
        ] {
            assert!(matches!(
                catalog.get(name).unwrap().target,
                Target::Evidence
            ));
        }
        check_schema(&catalog);
    }
    fn check_schema(catalog: &Catalog) {
        let tool = &catalog.get(bulk::BATCH_TOOL).unwrap().tool;
        let items = &tool.input_schema["properties"]["items"];
        assert_eq!(items["maxItems"], 128);
        assert!(items["items"]["properties"].get("program").is_none());
        assert!(items["items"]["properties"].get("evidence").is_some());
    }

    #[test]
    fn incomplete_native_capabilities_cannot_publish_batch() {
        for i in 0..6 {
            let mut s = schema();
            s.tools.remove(i);
            assert!(
                Catalog::from_schema(s)
                    .unwrap()
                    .get(bulk::BATCH_TOOL)
                    .is_none()
            );
        }
        let mut old = schema();
        old.tools[2].description = "part expected_applied".into();
        let catalog = Catalog::from_schema(old).unwrap();
        assert!(catalog.get(confidence::WRITE_ROUTE).is_none());
        assert!(catalog.get(bulk::BATCH_TOOL).is_none());
    }
}
