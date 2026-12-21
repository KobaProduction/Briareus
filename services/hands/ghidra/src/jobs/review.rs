//! Read-only projection of retained checkpoints. Keep the durable state and
//! strict coverage flags intact for old clients and job selection.
use super::*;

pub(super) fn warning_only(record: &Record) -> bool {
    let (Some(spec), Some(p)) = (&record.project_spec, &record.project_progress) else {
        return false;
    };
    record.state == State::Partial
        && record.native_termination_confirmed
        && partial_analysis(p, spec.export_c)
        && !p.guid_candidate_incomplete
        && !p.dispatch_incomplete
        && p.recovery_incomplete == 0
        && record.error.is_none()
        && !record.output_truncated
        && !record.output_discarded
        && (p.service_evidence_incomplete
            || p.uefi_typing_incomplete > 0
            || p.uefi_table_incomplete > 0
            || p.guid_discovery_incomplete > 0)
}

/// C output follows native link verification. An incomplete export can
/// still carry an intact graph. Never promote the job or select from it.
pub(super) fn incomplete_export(record: &Record) -> bool {
    let (Some(spec), Some(p)) = (&record.project_spec, &record.project_progress) else {
        return false;
    };
    matches!(record.state, State::Failed | State::Partial)
        && record.error.is_none()
        && confirmed_export_state(record, &record.project_id, spec)
        && spec.export_c
        && spec.refresh_link_paths.is_empty()
        && finished_with_missing_functions(p)
}

pub(super) fn finished_with_missing_functions(p: &Progress) -> bool {
    p.stage == "finished"
        && p.total > 0
        && p.verified == p.total
        && p.failed == 0
        && p.skipped == 0
        && p.firmware_failed == 0
        && p.firmware_mapping_unavailable == 0
        && !p.guid_candidate_incomplete
        && !p.dispatch_incomplete
        && p.export_incomplete > 0
        && p.functions_failed >= p.export_incomplete as u64
        && p.export_complete.checked_add(p.export_incomplete) == Some(p.total)
        && p.functions_not_attempted == 0
        && p.functions_unknown == 0
}

#[derive(Default)]
struct Queue {
    items: Vec<Value>,
    remaining: usize,
    scope: Option<String>,
    programs: std::collections::BTreeSet<String>,
}

impl Queue {
    fn add(&mut self, row: &Value, stage: &str, item: &Value) {
        let path = &row["path"];
        self.programs
            .insert(path.as_str().unwrap_or_default().into());
        if self.items.len() >= 64 {
            self.remaining += 1;
            return;
        }
        self.items.push(json!({"path":path,"program":row["name"],"stage":stage,
            "address":item.get("address").or_else(||row[stage]["evidence"].get("entry")),
            "space":item["address_space"],"reason":item.get("reason").or_else(||row[stage].get("reason")),
            "object":item.get("database_name").or_else(||item.get("type")),
            "reference":item.get("referenced_from").or_else(||item.get("write")).or_else(||item.get("reference")),
            "guid":item["guid"],"read_only_candidate":item["read_only_guid_candidate"]}));
    }

    fn stage(&mut self, row: &Value, stage: &str) {
        let proof = &row[stage];
        if proof["complete"] != false {
            return;
        }
        let mut shown = 0;
        for item in proof["samples"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| s["state"] == "blocked")
        {
            self.add(row, stage, item);
            shown += 1;
        }
        let count = proof["blocked_count"].as_u64().unwrap_or(0) as usize;
        if shown == 0 {
            self.add(row, stage, proof);
        }
        self.remaining += count.saturating_sub(shown);
    }

    fn accept(&mut self, row: &Value) {
        match row["event"].as_str() {
            Some("inventory") => self.scope = row["scope_sha256"].as_str().map(str::to_owned),
            Some("program_verified") => {
                if row["export"]["artifact"]["coverage"]["failed"]
                    .as_u64()
                    .unwrap_or(0)
                    > 0
                {
                    self.add(
                        row,
                        "export",
                        &json!({"reason":"C export missing functions",
                        "reference":row["export"]["artifact"]["workspace_path"]}),
                    );
                }
                for stage in ["uefi_typing", "uefi_tables", "guid_discovery"] {
                    self.stage(row, stage);
                }
            }
            Some("service_evidence_incomplete") => self.add(row, "service_evidence", row),
            _ => {}
        }
    }

    fn project(output: &str) -> Result<Self, EngineError> {
        let mut queue = Self::default();
        for line in output.lines() {
            if ![
                r#""inventory""#,
                r#""program_verified""#,
                r#""service_evidence_incomplete""#,
            ]
            .iter()
            .any(|name| line.contains(name))
            {
                continue;
            }
            let val: Value = serde_json::from_str(line).map_err(|_| storage())?;
            queue.accept(&val);
        }
        Ok(queue)
    }
}

pub(super) fn attach(record: &Record, result: &mut Value) -> Result<(), EngineError> {
    let Some(spec) = &record.project_spec else {
        return Ok(());
    };
    let warning = warning_only(record);
    let status = if warning {
        "completed_with_warnings"
    } else if incomplete_export(record) {
        "incomplete_c_export"
    } else if record.state == State::Succeeded {
        "completed"
    } else {
        return Ok(());
    };
    result["analysis_outcome"] = json!(status);
    result["link_scope"] = if !spec.refresh_link_paths.is_empty() {
        json!("incident_pairs_only")
    } else if spec.link_guid_candidates {
        json!("selected_inventory")
    } else {
        Value::Null
    };
    if record.output_discarded
        || record.output_truncated
        || (!warning && !spec.link_guid_candidates && !incomplete_export(record))
    {
        return Ok(());
    }
    confirmed_output_digest(record)?;
    let q = Queue::project(&record.output)?;
    let folder = spec
        .firmware_existing_folder
        .clone()
        .or_else(|| {
            spec.firmware_sha256
                .as_deref()
                .map(crate::firmware_job::folder)
        })
        .unwrap_or_else(|| spec.folder.clone());
    result["manual_review"] = json!({"items":q.items,"affected_program_count":q.programs.len(),
        "omitted_objects":q.remaining,"truncated":q.remaining>0,
        "refresh_folder":folder,"refresh_scope_sha256":q.scope,
        "refresh_requires_original_inventory":true});
    Ok(())
}
