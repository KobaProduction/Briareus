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
    by_stage: std::collections::BTreeMap<String, usize>,
    scope: Option<String>,
    programs: std::collections::BTreeSet<String>,
}

impl Queue {
    fn add(&mut self, row: &Value, stage: &str, item: &Value) {
        let path = &row["path"];
        self.programs
            .insert(path.as_str().unwrap_or_default().into());
        *self.by_stage.entry(stage.to_owned()).or_default() += 1;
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
        // A stage-level fallback already occupies one slot if there are no samples.
        let missing = count.saturating_sub(shown.max(1));
        self.remaining += missing;
        *self.by_stage.entry(stage.to_owned()).or_default() += missing;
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
            Some("service_evidence_incomplete") if row["reason"].is_null() => {
                // Older journals only carried counters. Keep the saved evidence intact.
                let mut item = row.clone();
                item["reason"] = json!(crate::project_relations::service_review_reason(row));
                self.add(row, "service_evidence", &item);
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

#[test]
fn review_counts_include_stages_after_the_preview_and_unsampled_objects() {
    let mut queue = Queue::default();
    for index in 0..65 {
        queue.accept(
            &json!({"event":"program_verified","path":format!("/{index}"),
            "uefi_typing":{"complete":false}}),
        );
    }
    queue.accept(&json!({"event":"program_verified","path":"/a",
        "guid_discovery":{"complete":false,"blocked_count":3,"samples":[]}}));
    queue.accept(&json!({"event":"service_evidence_incomplete","path":"/a","bounded":true}));
    assert_eq!(queue.by_stage["uefi_typing"], 65);
    assert_eq!(queue.by_stage["guid_discovery"], 3);
    assert_eq!(queue.by_stage["service_evidence"], 1);
    assert_eq!(queue.items.len(), 64);
    assert_eq!(queue.remaining, 5);
}

#[test]
fn legacy_service_review_distinguishes_limits_from_decompile_failures() {
    let queue = Queue::project(
        r#"{"event":"service_evidence_incomplete","path":"/a","bounded":true}
{"event":"service_evidence_incomplete","path":"/b","bounded":false,"decompile_failures":1}
{"event":"service_evidence_incomplete","path":"/c","reason":"confirmed native rejection"}"#,
    )
    .unwrap();
    assert_eq!(queue.items[0]["reason"], "service_limit_unspecified");
    assert_eq!(queue.items[1]["reason"], "service_decompile_failed");
    assert_eq!(queue.items[2]["reason"], "confirmed native rejection");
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
        "objects_by_stage":q.by_stage,"omitted_objects":q.remaining,"truncated":q.remaining>0,
        "refresh_folder":folder,"refresh_scope_sha256":q.scope,
        "refresh_requires_original_inventory":true});
    Ok(())
}
