use super::*;

impl Catalog {
    pub fn get(&self, name: &str) -> Option<&CatalogEntry> {
        self.0.get(name)
    }
    pub(crate) fn metric_names(&self) -> std::collections::BTreeSet<String> {
        self.0.keys().cloned().collect()
    }

    pub fn tools(&self) -> Vec<Tool> {
        self.0
            .get(help::TOOL)
            .into_iter()
            .chain(self.0.values().filter(|e| e.tool.name != help::TOOL))
            .map(|e| e.tool.clone())
            .collect()
    }
    // Projected discovery describes the public catalog, never worker state.
    pub fn groups(&self) -> Value {
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for e in self.0.values() {
            if let Some(group) = &e.group {
                groups.entry(group).or_default().push(e.tool.name.as_ref());
            }
        }
        let total: usize = groups.values().map(Vec::len).sum();
        json!({"total_tools":total,"groups":groups.into_iter().map(|(group,tools)|json!({"group":group,"loaded":true,"default":true,"tool_count":tools.len(),"tools":tools})).collect::<Vec<_>>()})
    }
    pub(super) fn catalog_query_error() -> ErrorData {
        ErrorData::invalid_params("Invalid catalog query", None)
    }

    pub(super) fn ensure_keys(arguments: &Arguments, allowed: &[&str]) -> Result<(), ErrorData> {
        if arguments.keys().all(|key| allowed.contains(&key.as_str())) {
            Ok(())
        } else {
            Err(Self::catalog_query_error())
        }
    }

    fn subject(arguments: &Arguments) -> Result<&str, ErrorData> {
        let value = arguments
            .get("subject")
            .and_then(Value::as_str)
            .ok_or_else(Self::catalog_query_error)?;
        if value.trim().is_empty() || value.len() > 2048 {
            return Err(Self::catalog_query_error());
        }
        Ok(value)
    }

    fn requested_tool_names(arguments: &Arguments) -> Result<Vec<&str>, ErrorData> {
        let names: Vec<_> = Self::subject(arguments)?
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        if names.is_empty() || names.len() > 100 || names.iter().any(|name| name.len() > 128) {
            return Err(Self::catalog_query_error());
        }
        Ok(names)
    }

    fn check_tools(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let names = Self::requested_tool_names(arguments)?;
        let results: Arguments = names
            .iter()
            .map(|name| {
                let status = if self.get(name).is_some() {
                    "callable"
                } else {
                    "not_found"
                };
                ((*name).into(), json!({"status":status}))
            })
            .collect();
        let count = results
            .values()
            .filter(|result| result.get("status").and_then(Value::as_str) == Some("callable"))
            .count();
        let requested = results.len();
        Ok(json!({"results":results,"summary":format!("{count}/{requested} callable")}))
    }

    fn matching_tools(&self, words: &[String]) -> Vec<Value> {
        self.0
            .values()
            .filter(|entry| {
                let description = entry.tool.description.as_deref().unwrap_or_default();
                let variants = entry
                    .variants
                    .as_ref()
                    .map(|variants| variants.keys().cloned().collect::<Vec<_>>().join(" "))
                    .unwrap_or_default();
                let text = format!("{} {description} {variants}", entry.tool.name).to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .map(Self::matched_tool_metadata)
            .collect()
    }

    fn matched_tool_metadata(entry: &CatalogEntry) -> Value {
        json!({
            "name":entry.tool.name,"status":"callable",
            "description":entry.tool.description
        })
    }

    fn search_tools(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let query = Self::subject(arguments)?;
        let limit = match arguments.get("limit") {
            None => 15,
            Some(value) => value
                .as_u64()
                .filter(|value| (1..=100).contains(value))
                .ok_or_else(Self::catalog_query_error)? as usize,
        };
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let matched = self.matching_tools(&words);
        let count = matched.len();
        let returned: Vec<_> = matched.into_iter().take(limit).collect();
        Ok(json!({"query":query,"match_count":count,"returned":returned.len(),"matches":returned}))
    }

    fn tool_help(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let operation = arguments
            .get("operation")
            .map(|value| value.as_str().ok_or_else(Self::catalog_query_error))
            .transpose()?;
        self.help_for(Self::subject(arguments)?, operation)
    }

    pub fn help_for(&self, name: &str, operation: Option<&str>) -> Result<Value, ErrorData> {
        if name.len() > 128 {
            return Err(Self::catalog_query_error());
        }
        let entry = self.get(name).ok_or_else(Self::catalog_query_error)?;
        if let Some(variants) = &entry.variants {
            return self.family_help(entry, variants, operation);
        }
        if operation.is_some() {
            return Err(Self::catalog_query_error());
        }
        Ok(self.tool_metadata_help(entry))
    }

    pub fn guidance_tools(&self) -> Vec<briareus_guidance::instructions::ToolChoice> {
        self.0
            .iter()
            .map(|(name, entry)| Self::guidance_choice(name, entry))
            .collect()
    }

    fn guidance_choice(
        name: &str,
        entry: &CatalogEntry,
    ) -> briareus_guidance::instructions::ToolChoice {
        let mut choice = help::choice(&entry.tool);
        choice.name = name.to_owned();
        choice.native = (!entry.native_name.is_empty()).then(|| entry.native_name.clone());
        if let Some(variants) = &entry.variants {
            choice.operations = variants.keys().cloned().collect();
            for (op, variant) in variants.iter() {
                choice
                    .variants
                    .insert(op.clone(), variant.native_name.clone());
                if let Some(text) = &variant.tool.description {
                    choice
                        .descriptions
                        .insert(choice.variant_key(op), text.to_string());
                }
            }
        }
        choice
    }

    pub fn guidance_targets(
        &self,
        tool: Option<&str>,
        operation: Option<&str>,
    ) -> Result<Vec<String>, ErrorData> {
        let mut keys = vec![String::new()];
        if let Some(name) = tool {
            let entry = self.get(name).ok_or_else(Self::catalog_query_error)?;
            let id = if entry.native_name.is_empty() {
                name
            } else {
                &entry.native_name
            };
            keys.push(format!("tool:{id}"));
            if let Some(op) = operation {
                Self::append_guidance_operation(&mut keys, entry, op)?;
            }
        } else if operation.is_some() {
            return Err(Self::catalog_query_error());
        }
        Ok(keys)
    }

    fn append_guidance_operation(
        keys: &mut Vec<String>,
        entry: &CatalogEntry,
        operation: &str,
    ) -> Result<(), ErrorData> {
        let variant = entry
            .variants
            .as_ref()
            .and_then(|v| v.get(operation))
            .ok_or_else(Self::catalog_query_error)?;
        keys.push(format!("operation:{}", variant.native_name));
        Ok(())
    }

    fn tool_metadata_help(&self, entry: &CatalogEntry) -> Value {
        let native = entry.native_name.as_str();
        let owner = if native.is_empty() {
            "analysis-g"
        } else {
            "ghidra"
        };
        let id = if native.is_empty() {
            Some(entry.tool.name.as_ref())
        } else {
            synthetic_operation_id(native).or_else(|| operations::known(native).map(|op| op.id))
        };
        let effect = semantic_effect(native);
        json!({"name":entry.tool.name,"description":entry.tool.description,
            "input_schema":entry.tool.input_schema.as_ref(),"owner":owner,
            "effect":effect,"vocabulary":self.1.as_str(),
            "operation_id":id})
    }

    fn family_help(
        &self,
        family: &CatalogEntry,
        variants: &BTreeMap<String, CatalogEntry>,
        operation: Option<&str>,
    ) -> Result<Value, ErrorData> {
        let Some(operation) = operation else {
            let names: Vec<_> = variants.keys().collect();
            return Ok(json!({"name":family.tool.name,"owner":"ghidra",
                "vocabulary":self.1.as_str(),"operations":names,
                "help":"Pass operation for its input schema and declared effect."}));
        };
        let entry = variants
            .get(operation)
            .ok_or_else(Self::catalog_query_error)?;
        Ok(
            json!({"family":family.tool.name,"operation":operation,"owner":"ghidra",
            "operation_id":entry.native_name,"input_schema":entry.tool.input_schema.as_ref(),
            "description":entry.tool.description,"effect":semantic_effect(&entry.native_name),
            "vocabulary":self.1.as_str()}),
        )
    }

    fn diagnostics(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let topic = DiagnosticTopic::parse(arguments)?;
        Self::ensure_keys(arguments, topic.allowed_keys())?;
        match topic {
            DiagnosticTopic::Capabilities => Ok(self.groups()),
            DiagnosticTopic::Vocabulary => match self.1 {
                VocabularyMode::Command => Ok(vocabulary::vocabulary()),
                VocabularyMode::Standard => Ok(vocabulary::vocabulary_for(self.1)),
            },
            DiagnosticTopic::Mode => Ok(json!({"mode":self.1.as_str()})),
            DiagnosticTopic::Search => self.search_tools(arguments),
            DiagnosticTopic::Check => self.check_tools(arguments),
            DiagnosticTopic::Help => self.tool_help(arguments),
            DiagnosticTopic::Health
            | DiagnosticTopic::Connection
            | DiagnosticTopic::Version
            | DiagnosticTopic::Storage
            | DiagnosticTopic::ProjectState => Err(Self::catalog_query_error()),
        }
    }

    pub fn local(&self, name: &str, args: &Arguments) -> Option<Result<Value, ErrorData>> {
        if name != "diagnostics" {
            return None;
        }
        if let Ok(topic) = DiagnosticTopic::parse(args)
            && topic.native_name().is_some()
        {
            return None;
        }
        Some(self.diagnostics(args))
    }
}
