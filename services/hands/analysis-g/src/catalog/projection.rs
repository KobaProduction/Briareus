use super::*;

/// One native Ghidra operation projected once at catalog admission.
pub(super) struct ToolProjection {
    native_name: String,
    group: Option<String>,
    mode: VocabularyMode,
    arguments: BTreeMap<String, String>,
}

fn clarify_required_program(schema: &mut Arguments) {
    let required = schema.get("required").and_then(Value::as_array);
    if !required.is_some_and(|items| items.iter().any(|item| item == "program")) {
        return;
    }
    let Some(value) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(program) = value.get_mut("program").and_then(Value::as_object_mut) else {
        return;
    };
    let description = program.get("description").and_then(Value::as_str);
    if description.is_some_and(|text| text.contains("omit to use the active program")) {
        program.insert(
            "description".into(),
            json!("Target program name (required; select the exact program explicitly)."),
        );
    }
}

impl ToolProjection {
    pub(super) fn new(tool: &Tool, mode: VocabularyMode) -> Result<Self, ErrorData> {
        let native_name = tool.name.to_string();
        if !valid_native_tool_name(&native_name) {
            return Err(invalid());
        }
        let group = tool
            .meta
            .as_ref()
            .and_then(|meta| meta.0.get("briareus"))
            .and_then(|value| value.get("native_group"))
            .and_then(Value::as_str)
            .map(|name| vocabulary::group_name_for(mode, name));
        Ok(Self {
            native_name,
            group,
            mode,
            arguments: BTreeMap::new(),
        })
    }

    fn collapsed_selector(&self) -> bool {
        self.group.is_some() && vocabulary::collapsed_selector(&self.native_name)
    }

    fn public_name(&self) -> String {
        if self.group.is_some() {
            vocabulary::tool_name_for(self.mode, &self.native_name)
        } else {
            self.native_name.clone()
        }
    }

    fn public_argument_name(&self, native: &str) -> Option<String> {
        if self.collapsed_selector() && native == "address" {
            return None;
        }
        Some(if self.group.is_some() {
            vocabulary::argument_name_for(self.mode, &self.native_name, native)
        } else {
            native.to_owned()
        })
    }

    fn insert_property(
        &mut self,
        native_name: String,
        value: Value,
        properties: &mut Arguments,
    ) -> Result<(), ErrorData> {
        let Some(public_name) = self.public_argument_name(&native_name) else {
            return Ok(());
        };
        if self
            .arguments
            .insert(public_name.clone(), native_name)
            .is_some()
        {
            return Err(invalid());
        }
        properties.insert(public_name, value);
        Ok(())
    }

    fn rewrite_properties(&mut self, schema: &mut Arguments) -> Result<(), ErrorData> {
        let original = schema
            .remove("properties")
            .and_then(|value| value.as_object().cloned())
            .ok_or_else(invalid)?;
        let mut properties = Arguments::new();
        for (name, value) in original {
            self.insert_property(name, value, &mut properties)?;
        }
        schema.insert("properties".into(), Value::Object(properties));
        Ok(())
    }

    fn required_argument(&self, native: &str) -> Result<Option<String>, ErrorData> {
        if let Some((public, _)) = self
            .arguments
            .iter()
            .find(|(_, candidate)| candidate.as_str() == native)
        {
            return Ok(Some(public.clone()));
        }
        if self.collapsed_selector() && native == "address" {
            Ok(None)
        } else {
            Err(invalid())
        }
    }

    fn ensure_collapsed_selector(&self, required: &mut Vec<String>) -> Result<(), ErrorData> {
        if !self.collapsed_selector() {
            return Ok(());
        }
        let selector = if self.mode == VocabularyMode::Command {
            "action"
        } else {
            "function"
        };
        if !self.arguments.contains_key(selector) {
            return Err(invalid());
        }
        if !required.iter().any(|name| name == selector) {
            required.push(selector.into());
        }
        Ok(())
    }

    fn rewrite_required(&self, schema: &mut Arguments) -> Result<(), ErrorData> {
        let mut required = Vec::new();
        if let Some(values) = schema.get("required").and_then(Value::as_array) {
            for value in values {
                let name = value.as_str().ok_or_else(invalid)?;
                required.extend(self.required_argument(name)?);
            }
        }
        self.ensure_collapsed_selector(&mut required)?;
        schema.insert("required".into(), json!(required));
        Ok(())
    }

    pub(super) fn project(mut self, mut tool: Tool) -> Result<(String, CatalogEntry), ErrorData> {
        let mut schema = (*tool.input_schema).clone();
        self.rewrite_properties(&mut schema)?;
        self.rewrite_required(&mut schema)?;
        clarify_required_program(&mut schema);
        let name = self.public_name();
        tool.name = name.clone().into();
        tool.input_schema = Arc::new(schema);
        tool.meta = None;
        let entry = CatalogEntry {
            tool,
            native_name: self.native_name,
            group: self.group,
            mode: self.mode,
            arguments: self.arguments,
            variants: None,
        };
        Ok((name, entry))
    }
}
