use super::*;

impl Session<'_> {
    pub(super) async fn read_evidence(&self, args: Args) -> Result<Value, EngineError> {
        let mut selector = confidence::read_selector(&confidence::parse_read(args)?)?;
        let native = self.dispatch(DOCUMENTATION, selector.clone()).await?;
        let address = selector["address"].clone();
        if let Some(reference) = confidence::stored_trace_reference(&native) {
            selector.insert("trace_reference".into(), json!(reference));
            let pin = ProgramPin::resolve(&native, &mut selector)?;
            let checked = self.dispatch(DOCUMENTATION, selector).await?;
            pin.verify(&checked)?;
            return annotated(&checked, &address);
        }
        annotated(&native, &address)
    }

    pub(super) async fn write_evidence(&self, mut args: Args) -> Result<Value, EngineError> {
        let expected = Revision::take(&mut args)?;
        let input = confidence::parse_write(args)?;
        let selector = Self::write_selector(&input)?;
        self.apply_evidence(input, selector, expected).await
    }

    fn write_selector(input: &confidence::WriteInput) -> Result<Args, EngineError> {
        let mut selector = confidence::read_selector(&confidence::ReadInput {
            project_id: input.project_id.clone(),
            program: input.program.clone(),
            address: input.address.clone(),
        })?;
        if input.confidence == confidence::Confidence::Traced {
            selector.insert("trace_reference".into(), json!(input.evidence.reference));
        }
        Ok(selector)
    }
    async fn apply_evidence(
        &self,
        mut input: confidence::WriteInput,
        mut selector: Args,
        expected: Option<Revision>,
    ) -> Result<Value, EngineError> {
        let prior = self.dispatch(DOCUMENTATION, selector.clone()).await?;
        let pin = ProgramPin::resolve(&prior, &mut selector)?;
        if let Some(revision) = expected {
            revision.verify(&prior, &json!(input.address))?;
        }
        input.program = pin.path.to_owned();
        let prepared = confidence::planned_write(&input, &prior)?;
        let result = self.dispatch(APPLY, prepared).await?;
        self.readback(input, selector, pin, result).await
    }

    async fn readback(
        &self,
        input: confidence::WriteInput,
        selector: Args,
        pin: ProgramPin<'_>,
        result: Value,
    ) -> Result<Value, EngineError> {
        let current = self
            .dispatch(DOCUMENTATION, selector)
            .await
            .map_err(|_| EngineError::OutcomeUnknown)?;
        pin.verify(&current)
            .map_err(|_| EngineError::OutcomeUnknown)?;
        let mut verified = confidence::verify_write(&input, &current).map_err(|_| {
            EngineError::TransferIncomplete(
                "Native annotation readback mismatch. Inspect the program before retrying.".into(),
            )
        })?;
        if let Some(autosave) = result.get("autosave") {
            verified["autosave"] = autosave.clone();
        }
        Ok(verified)
    }
}

// The interactive editor may hold a draft much longer than the MCP write.
// Compare the previous read as well as the transactional native CAS.
struct Revision {
    file_id: String,
    revision: String,
}

fn stamp(native: &Value, address: &Value) -> String {
    let source = json!([
        native["file_id"],
        native["source_path"],
        address,
        native["function_name"],
        native["plate_comment"]
    ]);
    hex(&Sha256::digest(source.to_string()))
}

fn annotated(native: &Value, address: &Value) -> Result<Value, EngineError> {
    let mut value = confidence::interpret(native)?;
    if native["file_id"].is_string() {
        value["file_id"] = native["file_id"].clone();
        value["revision"] = json!(stamp(native, address));
        value["session_generation"] = native["session_generation"].clone();
    }
    Ok(value)
}

impl Revision {
    fn take(args: &mut Args) -> Result<Option<Self>, EngineError> {
        match (args.remove("file_id"), args.remove("revision")) {
            (None, None) => Ok(None),
            (Some(Value::String(file_id)), Some(Value::String(revision))) => {
                Ok(Some(Self { file_id, revision }))
            }
            _ => Err(invalid("Expected both file_id and revision")),
        }
    }

    fn verify(&self, native: &Value, address: &Value) -> Result<(), EngineError> {
        if native["file_id"] != self.file_id || stamp(native, address) != self.revision {
            return Err(invalid(
                "Annotation changed since reading. Reload before editing.",
            ));
        }
        Ok(())
    }
}

#[test]
fn editor_rejects_an_older_note_even_when_the_name_did_not_change() {
    let mut source =
        json!({"file_id":"first","source_path":"/A/Foo","function_name":"f","plate_comment":"old"});
    let address = json!("ram:1000");
    let mut args = annotated(&source, &address)
        .unwrap()
        .as_object()
        .unwrap()
        .clone();
    let expected = Revision::take(&mut args).unwrap().unwrap();
    expected.verify(&source, &address).unwrap();
    assert!(expected.verify(&source, &json!("ram:2000")).is_err());
    source["plate_comment"] = json!("new");
    assert!(expected.verify(&source, &address).is_err());
    assert!(Revision::take(&mut Args::from_iter([("revision".into(), json!("old"))])).is_err());
}

// A short name is resolved only on the first read. Every subsequent call uses
// the canonical project path, plus the domain file ID inside the write CAS.
struct ProgramPin<'a> {
    path: &'a str,
    id: &'a str,
}

impl<'a> ProgramPin<'a> {
    fn resolve(prior: &'a Value, selector: &mut Args) -> Result<Self, EngineError> {
        let path = prior["source_path"]
            .as_str()
            .filter(|p| path_ok(p))
            .ok_or_else(protocol)?;
        let id = prior["file_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(protocol)?;
        let requested = selector["program"].as_str().ok_or_else(protocol)?;
        if requested.starts_with('/') && requested != path {
            return Err(invalid("Program identity changed"));
        }
        selector.insert("program".into(), json!(path));
        Ok(Self { path, id })
    }

    fn verify(&self, current: &Value) -> Result<(), EngineError> {
        if current["source_path"] != self.path || current["file_id"] != self.id {
            return Err(invalid("Program identity changed"));
        }
        Ok(())
    }
}

#[test]
fn short_name_is_resolved_once_and_readback_must_match_both_fields() {
    let original = json!({"source_path":"/A/Foo","file_id":"first"});
    let mut selector = Args::from_iter([("program".into(), json!("Foo"))]);
    let pin = ProgramPin::resolve(&original, &mut selector).unwrap();
    assert_eq!(selector["program"], "/A/Foo");
    pin.verify(&original).unwrap();
    let moved = json!({"source_path":"/B/Foo","file_id":"first"});
    assert!(pin.verify(&moved).is_err());
    assert!(ProgramPin::resolve(&moved, &mut selector).is_err());
    assert!(
        pin.verify(&json!({"source_path":"/A/Foo","file_id":"replacement"}))
            .is_err()
    );
    assert!(ProgramPin::resolve(&json!({"source_path":"/A/Foo"}), &mut selector).is_err());
}
