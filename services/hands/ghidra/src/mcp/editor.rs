//! Session guards belong to the Hand. Java validates each edit's file identity and old value.
use super::*;
use crate::projects::{ProjectCall, ProjectLease};
use serde_json::json;

fn guarded(path: &str) -> bool {
    matches!(
        path,
        "/rename_function"
            | "/set_comment"
            | "/rename_variables"
            | "/set_function_prototype"
            | "/set_variable_type"
            | "/create_label"
            | "/save_program"
    )
}

pub(crate) fn extend(path: &str, properties: &mut Arguments) {
    if guarded(path) {
        properties.insert("session_generation".into(),json!({"type":"string",
            "description":"Reject after project reopen. Use the generation from the editor read or session_info."}));
    }
    if path == "/save_program" {
        properties.insert("file_id".into(),json!({"type":"string",
            "description":"With session_generation and exact program path, require this open file."}));
    }
}

struct Save {
    path: String,
    file: String,
}

fn stale() -> EngineError {
    EngineError::CallerRejected(
        "Project session or program changed. Reload before editing or saving.".into(),
    )
}

impl Save {
    fn take(args: &mut Arguments, generation: Option<&str>) -> Result<Option<Self>, EngineError> {
        match (args.remove("file_id"), generation) {
            (None, None) => Ok(None),
            (Some(Value::String(file)), Some(_)) if !file.trim().is_empty() => {
                let path = string_arg(args, "program", true)?;
                if !crate::bulk::path_ok(path) {
                    return Err(EngineError::Invalid("exact program path"));
                }
                Ok(Some(Self {
                    path: path.to_owned(),
                    file,
                }))
            }
            _ => Err(EngineError::Invalid(
                "file_id and session_generation required together",
            )),
        }
    }

    async fn check(&self, lease: &mut ProjectLease<'_>) -> Result<(), EngineError> {
        let query = std::collections::BTreeMap::new();
        let call = ProjectCall::get(
            "/list_open_programs",
            &query,
            std::time::Duration::from_secs(30),
        );
        let inventory = lease.request(call).await?;
        self.check_inventory(&inventory)
    }

    fn check_inventory(&self, inventory: &Value) -> Result<(), EngineError> {
        let rows = inventory["programs"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?;
        let mut found = rows.iter().filter(|p| p["path"] == self.path);
        if found.next().is_none_or(|p| p["file_id"] != self.file) || found.next().is_some() {
            return Err(stale());
        }
        Ok(())
    }

    fn verify(&self, result: &mut Value) -> Result<(), EngineError> {
        if result["queued"] == true && result["saved"] == false {
            result["path"] = json!(self.path);
            result["file_id"] = json!(self.file);
        } else if !crate::projects::saved(result)
            || result["file_id"] != self.file
            || result["path"] != self.path
        {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }
}

pub(super) struct Guard {
    generation: Option<String>,
    save: Option<Save>,
    decompile_batch: bool,
}

impl Guard {
    pub(super) fn take(
        path: &str,
        args: &mut Arguments,
        pin: Option<&str>,
    ) -> Result<Self, EngineError> {
        let generation = Self::expected(path, args, pin)?;
        let save = if path == "/save_program" {
            Save::take(args, generation.as_deref())?
        } else {
            None
        };
        let decompile_batch = path == "/decompile_function"
            && args
                .get("functions")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
        Ok(Self {
            generation,
            save,
            decompile_batch,
        })
    }

    fn expected(
        path: &str,
        args: &mut Arguments,
        pin: Option<&str>,
    ) -> Result<Option<String>, EngineError> {
        // The panel supplies its own pin for opening a program. Consume it
        // here and check under the same lease as the other editor operations.
        if (guarded(path) || path == "/open_program")
            && let Some(value) = args.remove("session_generation")
        {
            let expected = value.as_str().filter(|s| !s.is_empty()).ok_or_else(stale)?;
            if pin.is_some_and(|g| g != expected) {
                return Err(stale());
            }
            return Ok(Some(expected.to_owned()));
        }
        Ok(pin.map(str::to_owned))
    }

    pub(super) async fn check(
        &self,
        lease: &mut ProjectLease<'_>,
        generation: Option<&str>,
    ) -> Result<(), EngineError> {
        self.check_generation(generation)?;
        if let Some(target) = &self.save {
            target.check(lease).await?;
        }
        Ok(())
    }

    fn check_generation(&self, generation: Option<&str>) -> Result<(), EngineError> {
        if self.generation.is_some() && self.generation.as_deref() != generation {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn receipt(
        &self,
        mut result: Value,
        path: &str,
        generation: Option<String>,
    ) -> Result<Value, EngineError> {
        if let Some(target) = &self.save {
            target.verify(&mut result)?;
        }
        if result.is_object()
            && !self.decompile_batch
            && matches!(
                path,
                "/list_functions_enhanced"
                    | "/get_function_by_address"
                    | "/decompile_function"
                    | "/get_function_documentation"
                    | "/save_program"
            )
        {
            result["session_generation"] = json!(generation);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_batch_default_still_returns_single_function_generation() {
        let path = "/decompile_function";
        for functions in ["", "  "] {
            let mut args = json!({"address":"1000","functions":functions,"structured":true})
                .as_object()
                .unwrap()
                .clone();
            let g = Guard::take(path, &mut args, None).unwrap();
            let result = g
                .receipt(json!({"name":"f"}), path, Some("token".into()))
                .unwrap();
            assert_eq!(result["session_generation"], "token");
        }
    }

    #[test]
    fn multi_function_decompilation_preserves_every_native_dictionary_key() {
        let path = "/decompile_function";
        for structured in [false, true] {
            let mut args = json!({"functions":"f,session_generation","structured":structured})
                .as_object()
                .unwrap()
                .clone();
            let g = Guard::take(path, &mut args, None).unwrap();
            let rows = json!({"f":"one","session_generation":"two"});
            assert_eq!(
                g.receipt(rows.clone(), path, Some("token".into())).unwrap(),
                rows
            );
        }
    }

    fn guard(path: &str) -> Guard {
        let mut args = json!({"program":"/Demo","file_id":"file","session_generation":"old"})
            .as_object()
            .unwrap()
            .clone();
        let guard = Guard::take(path, &mut args, None).unwrap();
        assert!(!args.contains_key("session_generation"));
        assert_eq!(args.contains_key("file_id"), path != "/save_program");
        guard
    }

    #[test]
    fn reopening_same_project_invalidates_both_editor_and_save() {
        for path in [
            "/open_program",
            "/set_function_prototype",
            "/set_variable_type",
            "/rename_function",
            "/rename_variables",
            "/set_comment",
            "/create_label",
            "/save_program",
        ] {
            let g = guard(path);
            assert!(g.check_generation(Some("replacement")).is_err());
            assert!(g.check_generation(None).is_err());
            g.check_generation(Some("old")).unwrap();
        }
        let g = Guard::take(crate::bulk::BATCH, &mut Arguments::new(), Some("old")).unwrap();
        assert!(g.check_generation(Some("new")).is_err());
    }

    #[test]
    fn guarded_save_checks_inventory_and_durable_receipt() {
        let g = guard("/save_program");
        let save = g.save.as_ref().unwrap();
        let mut file = json!({"path":"/Demo","file_id":"file","success":true});
        save.check_inventory(&json!({"programs":[file]})).unwrap();
        save.verify(&mut file).unwrap();
        file["file_id"] = json!("replacement");
        assert!(save.check_inventory(&json!({"programs":[file]})).is_err());
        assert!(save.verify(&mut file).is_err());
        let queued = json!({"queued":true,"saved":false});
        let result = g
            .receipt(queued, "/save_program", Some("old".into()))
            .unwrap();
        assert_eq!(result["file_id"], "file");
        assert_eq!(result["path"], "/Demo");
        assert_eq!(result["session_generation"], "old");
    }
}
