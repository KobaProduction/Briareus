use super::*;

impl Session<'_> {
    pub(super) async fn read_evidence(&self, args: Args) -> Result<Value, EngineError> {
        let mut selector = confidence::read_selector(&confidence::parse_read(args)?)?;
        let native = self.dispatch(DOCUMENTATION, selector.clone()).await?;
        if let Some(reference) = confidence::stored_trace_reference(&native) {
            selector.insert("trace_reference".into(), json!(reference));
            let pin = ProgramPin::resolve(&native, &mut selector)?;
            let checked = self.dispatch(DOCUMENTATION, selector).await?;
            pin.verify(&checked)?;
            return confidence::interpret(&checked);
        }
        confidence::interpret(&native)
    }

    pub(super) async fn write_evidence(&self, args: Args) -> Result<Value, EngineError> {
        let input = confidence::parse_write(args)?;
        let selector = Self::write_selector(&input)?;
        self.apply_evidence(input, selector).await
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
    ) -> Result<Value, EngineError> {
        let prior = self.dispatch(DOCUMENTATION, selector.clone()).await?;
        let pin = ProgramPin::resolve(&prior, &mut selector)?;
        input.program = pin.path.to_owned();
        let prepared = confidence::planned_write(&input, &prior)?;
        self.dispatch(APPLY, prepared).await?;
        let current = self
            .dispatch(DOCUMENTATION, selector)
            .await
            .map_err(|_| EngineError::OutcomeUnknown)?;
        pin.verify(&current)
            .map_err(|_| EngineError::OutcomeUnknown)?;
        confidence::verify_write(&input, &current).map_err(|_| {
            EngineError::TransferIncomplete(
                "Native annotation readback mismatch. Inspect the program before retrying.".into(),
            )
        })
    }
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
