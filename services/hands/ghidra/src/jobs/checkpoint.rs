use super::*;

#[derive(Default)]
pub(super) struct ProjectCheckpoint {
    pub(super) inventory: Option<Value>,
    pub(super) firmware_inventory: Option<Value>,
    pub(super) firmware_bindings: BTreeMap<String, Value>,
    pub(super) verified: BTreeMap<String, Value>,
    pub(super) summary: Option<Value>,
    pub(super) relation_summary: Option<Value>,
}

fn unique_checkpoint(slot: &mut Option<Value>, value: Value) -> Result<(), EngineError> {
    if slot.replace(value).is_some() {
        return Err(storage());
    }
    Ok(())
}

fn unique_program_checkpoint(
    rows: &mut BTreeMap<String, Value>,
    value: Value,
) -> Result<(), EngineError> {
    let path = value["path"].as_str().ok_or_else(storage)?.to_owned();
    if rows.insert(path, value).is_some() {
        return Err(storage());
    }
    Ok(())
}

fn confirmed_firmware_scope(
    inventory: &Value,
    rows: &[Value],
    expected: &str,
    progress: &Progress,
    paths: &std::collections::BTreeSet<String>,
) -> bool {
    let sources: Option<std::collections::BTreeSet<_>> = rows
        .iter()
        .map(|row| row["path"].as_str().map(str::to_owned))
        .collect();
    inventory["container_sha256"] == expected
        && rows.len() == progress.firmware_total
        && progress.firmware_imported == paths.len()
        && progress.firmware_failed == 0
        && sources.as_ref() == Some(paths)
        && rows.len() == paths.len()
}

fn checkpoint_inventory_paths(
    inventory: &Value,
) -> Result<std::collections::BTreeSet<String>, EngineError> {
    let programs = inventory["programs"].as_array().ok_or_else(storage)?;
    let mut paths = std::collections::BTreeSet::new();
    for row in programs {
        let path = row["path"]
            .as_str()
            .filter(|path| project_analysis::valid_path(path))
            .ok_or_else(storage)?;
        if !paths.insert(path.to_owned()) {
            return Err(storage());
        }
    }
    Ok(paths)
}

fn checkpoint_paths_valid(
    paths: &std::collections::BTreeSet<String>,
    checkpoint: &ProjectCheckpoint,
    inventory: &Value,
    progress: &Progress,
) -> bool {
    paths.len() <= project_analysis::MAX_PROGRAMS
        && paths.len() == progress.total
        && checkpoint.verified.len() == progress.verified
        && checkpoint.verified.keys().all(|path| paths.contains(path))
        && inventory["inventory_sha256"].as_str() == progress.inventory_sha256.as_deref()
}
impl ProjectCheckpoint {
    pub(super) fn parse(output: &str) -> Result<Self, EngineError> {
        let mut checkpoint = Self::default();
        for line in output.lines() {
            let value: Value = serde_json::from_str(line).map_err(|_| storage())?;
            checkpoint.accept(value)?;
        }
        Ok(checkpoint)
    }

    fn accept(&mut self, value: Value) -> Result<(), EngineError> {
        match value["event"].as_str() {
            Some("inventory") => unique_checkpoint(&mut self.inventory, value),
            Some("firmware_inventory") => unique_checkpoint(&mut self.firmware_inventory, value),
            Some("firmware_section_verified") => {
                unique_program_checkpoint(&mut self.firmware_bindings, value)
            }
            Some("program_verified") => unique_program_checkpoint(&mut self.verified, value),
            Some("guid_candidate_summary") => unique_checkpoint(&mut self.relation_summary, value),
            Some("summary") => unique_checkpoint(&mut self.summary, value),
            _ => Ok(()),
        }
    }

    pub(super) fn paths(
        &self,
        progress: &Progress,
    ) -> Result<std::collections::BTreeSet<String>, EngineError> {
        let inventory = self.inventory.as_ref().ok_or(EngineError::Invalid(
            "job has no confirmed program inventory",
        ))?;
        let paths = checkpoint_inventory_paths(inventory)?;
        if !checkpoint_paths_valid(&paths, self, inventory, progress) {
            return Err(storage());
        }
        Ok(paths)
    }

    pub(super) fn firmware_verified(
        &self,
        spec: &ProjectAnalysisJob,
        progress: &Progress,
        paths: &std::collections::BTreeSet<String>,
    ) -> bool {
        let Some(expected) = &spec.firmware_sha256 else {
            return true;
        };
        let Some(inventory) = &self.firmware_inventory else {
            return false;
        };
        let Some(rows) = inventory["planned"].as_array() else {
            return false;
        };
        confirmed_firmware_scope(inventory, rows, expected, progress, paths)
            && self.firmware_bindings.len() == paths.len()
            && rows.iter().all(|row| self.firmware_row_verified(row))
    }

    fn firmware_row_verified(&self, row: &Value) -> bool {
        let Some(path) = row["path"].as_str() else {
            return false;
        };
        let (Some(binding), Some(program)) =
            (self.firmware_bindings.get(path), self.verified.get(path))
        else {
            return false;
        };
        let identity = &program["export"]["identity"];
        binding["section_sha256"] == row["section_sha256"]
            && identity["source_sha256"] == row["section_sha256"]
            && identity["domain_file_id"] == binding["domain_file_id"]
            && identity["language"] == binding["language"]
            && row["section_sha256"]
                .as_str()
                .is_some_and(crate::firmware_job::valid_sha)
            && binding["native_mapping_verified"] == true
    }
}

#[derive(Default)]
pub(super) struct ArtifactAudit {
    pub(super) verified: usize,
    pub(super) functions: u64,
    pub(super) external: u64,
    pub(super) bytes: u64,
    pub(super) problems: Vec<Value>,
}

impl ArtifactAudit {
    fn record_proof(
        &mut self,
        proof: crate::project_export::ExportProof,
    ) -> Result<(), EngineError> {
        self.verified += 1;
        self.functions = self
            .functions
            .checked_add(proof.functions)
            .ok_or_else(storage)?;
        self.external = self
            .external
            .checked_add(proof.external)
            .ok_or_else(storage)?;
        self.bytes = self.bytes.checked_add(proof.bytes).ok_or_else(storage)?;
        Ok(())
    }

    async fn inspect(
        &mut self,
        path: &str,
        row: Option<&Value>,
        transfers: &crate::transfer::Transfers,
    ) -> Result<(), EngineError> {
        let problem = match row {
            None => Some("program has no verified checkpoint"),
            Some(row) if row["native_analyzed_flag"] != true => {
                Some("native analysis not verified")
            }
            Some(row) => self.inspect_export(path, row, transfers).await?,
        };
        if let Some(reason) = problem
            && self.problems.len() < 32
        {
            self.problems.push(json!({"path":path,"reason":reason}));
        }
        Ok(())
    }

    fn validated_export_row(row: &Value) -> Result<(&Value, &Value), &'static str> {
        let identity = &row["export"]["identity"];
        let artifact = &row["export"]["artifact"];
        if identity["resume_identity_verified"] != true
            || identity["function_count"] != row["function_count"]
        {
            return Err("stable native export identity not verified");
        }
        if artifact["coverage"]["complete"] != true {
            return Err("C coverage incomplete");
        }
        Ok((identity, artifact))
    }

    async fn inspect_export(
        &mut self,
        path: &str,
        row: &Value,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Option<&'static str>, EngineError> {
        let (identity, artifact) = match Self::validated_export_row(row) {
            Ok(fields) => fields,
            Err(reason) => return Ok(Some(reason)),
        };
        match crate::project_export::verify_complete_export(transfers, path, identity, artifact)
            .await
        {
            Ok(proof) => {
                self.record_proof(proof)?;
                Ok(None)
            }
            Err(_) => Ok(Some(
                "C artifact missing, altered or inconsistent with recorded inventory",
            )),
        }
    }

    pub(super) async fn inspect_all(
        &mut self,
        paths: &std::collections::BTreeSet<String>,
        checkpoint: &ProjectCheckpoint,
        transfers: &crate::transfer::Transfers,
    ) -> Result<(), EngineError> {
        for path in paths {
            self.inspect(path, checkpoint.verified.get(path), transfers)
                .await?;
        }
        Ok(())
    }

    pub(super) fn complete_c(&self, planned: usize, progress: &Progress) -> bool {
        self.verified == planned
            && planned > 0
            && self.functions == progress.functions_succeeded
            && self.external == progress.external_without_local_body
            && self.bytes == progress.export_bytes
            && progress.export_complete == planned
            && progress.functions_failed == 0
            && progress.functions_unknown == 0
            && progress.functions_not_attempted == 0
            && progress.export_incomplete == 0
    }
}
