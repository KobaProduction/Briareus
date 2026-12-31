use super::*;

fn inventory_query(filter: Value) -> NativeSchema {
    serde_json::from_value(json!({"tools":[{
        "path":"/list_functions_enhanced","method":"GET","params":[
            {"name":"offset","type":"integer","source":"query"},
            {"name":"limit","type":"integer","source":"query"},
            {"name":"program","type":"string","source":"query"},filter
        ]
    }]}))
    .unwrap()
}

#[test]
fn recovery_only_catalog_exposes_management_without_native_schema() {
    let runtime = CatalogRuntime {
        management: true,
        supervisor: true,
        ..Default::default()
    };
    let catalog = runtime.recovery_only();
    let result = catalog.check("recover_worker,list_projects");
    assert_eq!(result["summary"], "2/2 callable");
}

#[test]
fn sweep_accepts_only_an_optional_empty_inventory_filter() {
    let filter = json!({"name":"filter","type":"string","source":"query","default":""});
    let mut schema = inventory_query(filter.clone());
    jobs::unfiltered_inventory(&mut schema);
    assert_eq!(schema.tools[0].params.len(), 3);
    for (key, value) in [
        ("default", json!("main")),
        ("source", json!("body")),
        ("type", json!("integer")),
        ("name", json!("other")),
        ("required", json!(true)),
    ] {
        let mut bad = filter.clone();
        bad[key] = value;
        let mut incompatible = inventory_query(bad);
        jobs::unfiltered_inventory(&mut incompatible);
        assert_eq!(incompatible.tools[0].params.len(), 4);
    }
}

#[cfg(test)]
#[test]
fn decompiler_contract_allows_only_optional_structured_query_extension() {
    let route = CORE_JOB_ROUTES[0];
    let params: Vec<_> = route
        .2
        .iter()
        .map(|(name, kind, source)| json!({"name":name,"type":kind,"source":source}))
        .collect();
    let mut tool: NativeTool = serde_json::from_value(json!({
        "path":route.0,"method":route.1,"params":params
    }))
    .unwrap();
    assert!(has_job_route_contract(&tool, route));
    check_structured_query_extension(&mut tool, route);
}

#[cfg(test)]
fn check_structured_query_extension(tool: &mut NativeTool, route: JobRoute) {
    tool.params.push(
        serde_json::from_value(json!({
            "name":"structured","type":"boolean","source":"query"
        }))
        .unwrap(),
    );
    assert!(has_job_route_contract(tool, route));
    tool.params.last_mut().unwrap().required = true;
    assert!(!has_job_route_contract(tool, route));
    tool.params.last_mut().unwrap().required = false;
    tool.params.last_mut().unwrap().name = "unknown".into();
    assert!(!has_job_route_contract(tool, route));
}

#[cfg(test)]
mod compact_mapping_contract_tests {
    use super::*;

    fn binding_parameter(name: &str) -> Value {
        json!({"name":name,"type":"string","source":"body","required":true})
    }

    fn native_binding_fixture() -> NativeTool {
        let params: Vec<_> = [
            "file_path",
            "sha256",
            "section_path",
            "section_sha256",
            "program_path",
            "domain_file_id",
        ]
        .iter()
        .map(|name| binding_parameter(name))
        .collect();
        serde_json::from_value(json!({
            "path":"/bind_firmware_existing_section",
            "method":"POST","params":params
        }))
        .unwrap()
    }

    fn exact_repair_param() -> NativeParam {
        serde_json::from_value(json!({
            "name":"repair_compact_pe_mappings","type":"boolean",
            "source":"body","required":false,"default":"false"
        }))
        .unwrap()
    }

    #[test]
    fn binding_remains_compatible_but_repair_requires_exact_optional_descriptor() {
        let mut tool = native_binding_fixture();
        let original = transfer_contract(&NativeSchema {
            tools: vec![tool.clone()],
        });
        assert!(original.contains_key(&tool.path));
        assert!(!compact_pe_repair_parameter(&original[&tool.path]));
        tool.params.push(exact_repair_param());
        let exact = transfer_contract(&NativeSchema {
            tools: vec![tool.clone()],
        });
        assert!(compact_pe_repair_parameter(&exact[&tool.path]));
        tool.params.last_mut().unwrap().required = true;
        assert!(transfer_contract(&NativeSchema { tools: vec![tool] }).is_empty());
    }
}

#[cfg(test)]
mod catalog_query_contract_tests {
    use super::*;

    #[test]
    fn check_summary_counts_unique_result_entries() {
        let native: NativeTool = serde_json::from_value(json!({
            "path":"/list_open_programs","method":"GET","params":[]
        }))
        .unwrap();
        let catalog = Catalog::from_schema(NativeSchema {
            tools: vec![native],
        })
        .unwrap();
        let result = catalog.check("list_projects,list_projects,missing");
        assert_eq!(result["summary"], "1/2 callable");
        assert_eq!(result["results"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn native_cross_project_copy_descriptor_is_narrow_and_explicit() {
        let copy = cross_project_copy_entry();
        let schema = &copy.tool.input_schema;
        assert_eq!(copy.tool.name, "start_cross_project_copy_job");
        assert_eq!(
            schema["properties"]["mode"]["enum"],
            json!(["copy", "move"])
        );
        let required = schema["required"].as_array().unwrap();
        for name in ["source_project_id", "destination_project_id"] {
            assert!(required.contains(&json!(name)));
        }
        assert!(schema["properties"].get("renames").is_none());
    }
}
