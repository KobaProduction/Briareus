use super::*;

impl Catalog {
    pub fn new(tools: Vec<Tool>) -> Result<Self, ErrorData> {
        Self::with_mode(tools, VocabularyMode::Command)
    }

    pub fn mode(&self) -> VocabularyMode {
        self.1
    }

    pub fn with_mode(tools: Vec<Tool>, mode: VocabularyMode) -> Result<Self, ErrorData> {
        let names: Vec<_> = tools.iter().map(|tool| tool.name.to_string()).collect();
        families::checked_mapping()?;
        Self::validate_inventory(&names)?;
        let mut entries = Self::project_native(tools, mode)?;
        Self::insert_synthetic(&mut entries, mode, &names)?;
        if entries.is_empty() {
            return Err(invalid());
        }
        Self::insert_diagnostics(&mut entries, mode)?;
        Self::insert_help(&mut entries, mode)?;
        Ok(Self(Arc::new(entries), mode))
    }

    fn insert_help(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
    ) -> Result<(), ErrorData> {
        let tool = help::tool();
        let name = tool.name.to_string();
        let entry = CatalogEntry {
            tool,
            native_name: String::new(),
            group: None,
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        if entries.insert(name, entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn validate_inventory(names: &[String]) -> Result<(), ErrorData> {
        if names.is_empty()
            || names.len() > 1024
            || names.iter().any(|name| !valid_native_tool_name(name))
        {
            return Err(invalid());
        }
        if hashes::any_source_present(names) && !hashes::source_ready(names) {
            return Err(invalid());
        }
        if annotations::any_source_present(names) && !annotations::source_ready(names) {
            return Err(invalid());
        }
        if query::any_native_source_present(names) && !query::all_native_sources_present(names) {
            return Err(invalid());
        }
        Self::validate_reference_inventory(names)
    }

    fn validate_reference_inventory(names: &[String]) -> Result<(), ErrorData> {
        for kind in [true, false] {
            if references::any_source_present(names, kind) && !references::source_ready(names, kind)
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn project_native(
        tools: Vec<Tool>,
        mode: VocabularyMode,
    ) -> Result<BTreeMap<String, CatalogEntry>, ErrorData> {
        let mut grouped: BTreeMap<String, BTreeMap<String, CatalogEntry>> = BTreeMap::new();
        let mut semantic = BTreeMap::new();
        for tool in tools {
            if let Some(entry) = Self::evidence_entry(&tool, mode) {
                Self::insert_unique(&mut semantic, entry.tool.name.to_string(), entry)?;
                continue;
            }
            let id = tool.name.as_ref();
            let Some(group) = families::group(id).filter(|_| publish_native_tool(id)) else {
                continue;
            };
            let (_, mut entry) = ToolProjection::new(&tool, mode)?.project(tool)?;
            let name = families::operation(&entry.native_name, mode);
            entry.tool.name = name.clone().into();
            let variants = grouped.entry(group.into()).or_default();
            Self::insert_unique(variants, name, entry)?;
        }
        Self::materialize_families(grouped, mode, semantic)
    }

    fn materialize_families(
        grouped: BTreeMap<String, BTreeMap<String, CatalogEntry>>,
        mode: VocabularyMode,
        mut entries: BTreeMap<String, CatalogEntry>,
    ) -> Result<BTreeMap<String, CatalogEntry>, ErrorData> {
        for (group, variants) in grouped {
            let (name, entry) = Self::family_entry(&group, variants, mode)?;
            if entries.insert(name, entry).is_some() {
                return Err(invalid());
            }
        }
        Ok(entries)
    }

    fn family_entry(
        group: &str,
        variants: BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
    ) -> Result<(String, CatalogEntry), ErrorData> {
        let name = families::name(group, mode);
        let names: Vec<_> = variants.keys().cloned().collect();
        let schemas: Vec<Value> = variants
            .values()
            .map(|variant| Value::Object(variant.tool.input_schema.as_ref().clone()))
            .collect();
        let refs: Vec<_> = schemas.iter().collect();
        let schema = families::public_schema(&names, &refs)?;
        let tool = Tool::new(name.clone(), families::description(group), schema);
        let entry = CatalogEntry {
            tool,
            native_name: format!("family:{group}"),
            group: Some(group.into()),
            mode,
            arguments: BTreeMap::new(),
            variants: Some(Arc::new(variants)),
        };
        Ok((name, entry))
    }

    fn insert_synthetic(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        names: &[String],
    ) -> Result<(), ErrorData> {
        Self::insert_query(entries, mode, query::all_native_sources_present(names))?;
        let analysis = names.iter().any(|name| name == analysis_job::NATIVE_ID);
        Self::insert_analysis_job(entries, mode, analysis)?;
        Self::insert_hashes(entries, mode, hashes::source_ready(names))?;
        Self::insert_scripts(entries, mode, scripts::supported(names))?;
        Self::insert_scoped_metadata(entries, mode, names)
    }

    fn command_name(native: &str) -> Option<&'static str> {
        Some(match native {
            READ => "read_action_evidence",
            WRITE => "annotate_action",
            STATS => STATS,
            BATCH => "batch_annotate_actions",
            _ => return None,
        })
    }

    fn evidence_entry(upstream: &Tool, mode: VocabularyMode) -> Option<CatalogEntry> {
        let native = upstream.name.as_ref();
        let command = Self::command_name(native)?;
        let mut tool = upstream.clone();
        if mode == VocabularyMode::Command {
            tool.name = command.into();
        }
        Some(CatalogEntry {
            tool,
            mode,
            native_name: native.to_owned(),
            group: Some("evidence".into()),
            arguments: BTreeMap::new(),
            variants: None,
        })
    }

    fn insert_scoped_metadata(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        names: &[String],
    ) -> Result<(), ErrorData> {
        for kind in [true, false] {
            if references::source_ready(names, kind) {
                Self::insert_references(entries, mode, kind)?;
            }
            if annotations::source_ready(names) {
                Self::insert_annotations(entries, mode, kind)?;
            }
        }
        Ok(())
    }

    fn insert_unique(
        entries: &mut BTreeMap<String, CatalogEntry>,
        name: String,
        entry: CatalogEntry,
    ) -> Result<(), ErrorData> {
        if entries.insert(name, entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn insert_diagnostics(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
    ) -> Result<(), ErrorData> {
        let name = "diagnostics";
        if entries.contains_key(name) {
            return Err(invalid());
        }
        entries.insert(name.into(), Self::diagnostics_entry(mode));
        Ok(())
    }

    fn diagnostics_entry(mode: VocabularyMode) -> CatalogEntry {
        let arguments = ["topic", "subject", "operation", "limit", "project_id"]
            .map(|value| (value.to_owned(), value.to_owned()))
            .into_iter()
            .collect();
        CatalogEntry {
            tool: diagnostics_tool(mode),
            native_name: String::new(),
            group: None,
            mode,
            arguments,
            variants: None,
        }
    }

    fn insert_query(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        supported: bool,
    ) -> Result<(), ErrorData> {
        if !supported {
            return Ok(());
        }
        let name = query::public_name(mode);
        let entry = CatalogEntry {
            tool: query::tool(mode),
            native_name: query::ROUTE_ID.into(),
            group: Some(vocabulary::group_name_for(mode, "function")),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        if entries.insert(name.into(), entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn insert_analysis_job(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        supported: bool,
    ) -> Result<(), ErrorData> {
        if !supported {
            return Ok(());
        }
        let name = analysis_job::NATIVE_ID;
        let entry = CatalogEntry {
            tool: analysis_job::tool(),
            native_name: analysis_job::ROUTE_ID.into(),
            group: None,
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        if entries.insert(name.into(), entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn insert_scripts(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        modes: scripts::SourceModes,
    ) -> Result<(), ErrorData> {
        if !modes.inline && !modes.stored {
            return Ok(());
        }
        let name = scripts::public_name();
        let entry = CatalogEntry {
            tool: scripts::tool(modes),
            native_name: scripts::ROUTE_ID.into(),
            group: Some("jobs".into()),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        Self::insert_unique(entries, name.into(), entry)
    }

    fn insert_hashes(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        supported: bool,
    ) -> Result<(), ErrorData> {
        if !supported {
            return Ok(());
        }
        let name = hashes::public_name(mode);
        let entry = CatalogEntry {
            tool: hashes::tool(mode),
            native_name: hashes::ROUTE_ID.into(),
            group: Some("hashes".into()),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        if entries.insert(name.into(), entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn insert_references(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        call: bool,
    ) -> Result<(), ErrorData> {
        let name = references::public_name(mode, call);
        let id = if call {
            references::ACTION_ROUTE
        } else {
            references::REFERENCE_ROUTE
        };
        let group = if call { "function" } else { "reference" };
        let entry = CatalogEntry {
            tool: references::tool(mode, call),
            native_name: id.into(),
            group: Some(vocabulary::group_name_for(mode, group)),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        Self::insert_unique(entries, name.into(), entry)
    }

    fn insert_annotations(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        write: bool,
    ) -> Result<(), ErrorData> {
        let name = annotations::public_name(write);
        let id = if write {
            annotations::WRITE_ROUTE
        } else {
            annotations::READ_ROUTE
        };
        let entry = CatalogEntry {
            tool: annotations::tool(write),
            native_name: id.into(),
            group: Some("annotations".into()),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        Self::insert_unique(entries, name.into(), entry)
    }
}
