mod inflight;
mod receipt;
use super::*;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    program: String,
    file_id: String,
    request_id: String,
    items: Vec<Value>,
}

struct Work {
    batch: Batch,
    digest: String,
    valid: BTreeMap<usize, confidence::WriteInput>,
    results: Vec<Value>,
    completed: bool,
    confirmed: BTreeSet<usize>,
    attempted: BTreeSet<usize>,
}

impl Work {
    fn parse(args: Args) -> Result<Batch, EngineError> {
        let batch: Batch = serde_json::from_value(Value::Object(args))
            .map_err(|_| invalid("Expected program, file_id, request_id UUID and items"))?;
        if !path_ok(&batch.program)
            || batch.file_id.is_empty()
            || batch.file_id.len() > 512
            || !(1..=128).contains(&batch.items.len())
            || !uuid::Uuid::try_parse(&batch.request_id)
                .is_ok_and(|id| !id.is_nil() && id.to_string() == batch.request_id)
        {
            return Err(invalid(
                "Expected exact program path, nonzero UUID and 1..128 items",
            ));
        }
        Ok(batch)
    }

    fn new(project: &str, args: Args) -> Result<Self, EngineError> {
        let digest = hex(&Sha256::digest(Value::Object(args.clone()).to_string()));
        let batch = Self::parse(args)?;
        let mut work = Self {
            batch,
            digest,
            valid: BTreeMap::new(),
            results: Vec::new(),
            completed: false,
            confirmed: BTreeSet::new(),
            attempted: BTreeSet::new(),
        };
        work.validate_items(project);
        Ok(work)
    }

    fn validate_items(&mut self, project: &str) {
        for (index, item) in self.batch.items.iter().enumerate() {
            let mut row = json!({"index":index,"address":item["address"],"status":"pending"});
            match validate(project, &self.batch.program, item) {
                Ok(write) => {
                    self.valid.insert(index, write);
                }
                Err(e) => reject(&mut row, "rejected", &e.to_string()),
            }
            self.results.push(row);
        }
    }

    fn envelope(&self, items: &[Value], finish: bool) -> Value {
        let mut body = json!({"request_id":self.batch.request_id,"digest":self.digest,
            "file_id":self.batch.file_id,"items":items,"expected_applied":self.confirmed,
            "expected_attempted":self.attempted,"finish":finish});
        if finish {
            body["verify"] = json!(self.selectors());
        }
        body
    }

    async fn request(
        &self,
        session: &Session<'_>,
        route: &'static str,
        items: &[Value],
        finish: bool,
    ) -> Result<Value, EngineError> {
        session
            .call(
                route,
                json!({"program":self.batch.program}),
                self.envelope(items, finish),
            )
            .await
    }

    fn preflight(&mut self, reply: &Value) -> Result<Vec<Value>, EngineError> {
        if reply["file_id"] != self.batch.file_id {
            return Err(invalid("Program identity changed"));
        }
        self.completed = receipt::read(reply)?;
        self.plan_rows(reply)
    }
    fn plan_rows(&mut self, reply: &Value) -> Result<Vec<Value>, EngineError> {
        let mut seen = BTreeSet::new();
        let mut planned = Vec::new();
        for row in checked_rows(reply, self.valid.keys().copied())? {
            let index = index_of(row)?;
            self.remember(index, row)?;
            let out = &mut self.results[index];
            if let Some(reason) = preflight_issue(row, &mut seen)? {
                reject(out, "rejected", reason);
                continue;
            }
            if let Some(item) = prepare(index, &self.valid[&index], row, out) {
                planned.push(item);
            }
        }
        Ok(planned)
    }

    fn readback(&mut self, reply: &Value, chunk: &[Value]) -> Result<(), EngineError> {
        if reply["file_id"] != self.batch.file_id {
            return Err(protocol());
        }
        let ids = chunk.iter().map(index_of).collect::<Result<Vec<_>, _>>()?;
        for row in checked_rows(reply, ids.into_iter())? {
            let index = index_of(row)?;
            self.remember(index, row)?;
            if !self.attempted.contains(&index) {
                return Err(protocol());
            }
            self.read_one(index, row);
        }
        Ok(())
    }

    fn remember(&mut self, index: usize, row: &Value) -> Result<(), EngineError> {
        receipt::row(row, self.completed)?;
        if row["attempted"] == true {
            self.attempted.insert(index);
        }
        if row["applied"] == true {
            self.confirmed.insert(index);
        }
        Ok(())
    }

    fn read_one(&mut self, index: usize, row: &Value) {
        let out = &mut self.results[index];
        if let Some(reason) = row["reason"].as_str() {
            reject(out, failure_status(row), reason);
        } else if row["applied"] == true
            && confidence::verify_write(&self.valid[&index], row).is_ok()
        {
            let status = if row["replayed"] == true {
                "already_applied"
            } else {
                "applied"
            };
            accept(out, status, row);
        } else {
            reject(out, "unknown", "Native readback mismatch");
        }
    }

    fn selectors(&self) -> Vec<Value> {
        self.valid
            .iter()
            .map(|(i, input)| selector(*i, input))
            .collect()
    }

    fn verify_final(&mut self, receipt: &Value) -> Result<(), EngineError> {
        receipt::finish(receipt, self.completed)?;
        if receipt["file_id"] != self.batch.file_id {
            return Err(protocol());
        }
        let rows = receipt["verified"].as_array().ok_or_else(protocol)?;
        let mut seen = BTreeSet::new();
        for row in rows {
            let i = index_of(row)?;
            if !seen.insert(i) {
                return Err(protocol());
            }
            self.verify_one(i, row)?;
        }
        if self.confirmed != seen {
            return Err(protocol());
        }
        Ok(())
    }

    fn verify_one(&mut self, i: usize, row: &Value) -> Result<(), EngineError> {
        let input = self.valid.get(&i).ok_or_else(protocol)?;
        let out = &mut self.results[i];
        if row["readback_error"] == true {
            reject(out, "unknown", "Final readback failed");
        } else if confidence::verify_write(input, row).is_err() {
            reject(
                out,
                "conflict",
                "Annotation changed before final verification",
            );
        }
        Ok(())
    }

    fn finish(mut self, project: &str, receipt: &Value) -> Value {
        let saved = receipt::finish(receipt, self.completed).is_ok() && receipt["saved"] == true;
        for row in &mut self.results {
            if row["status"] == "pending" {
                reject(
                    row,
                    "unknown",
                    "Unconfirmed dispatch. Check project state before reconciling",
                );
            }
            if accepted(row) {
                row["saved"] = json!(saved);
            }
        }
        json!({"project_id":project,"program":self.batch.program,"request_id":self.batch.request_id,
            "saved":saved,"completed":saved,"save_attempted":receipt["save_attempted"],"save_error":receipt["save_error"],
            "items":self.results})
    }
}

fn accepted(row: &Value) -> bool {
    row["status"] == "applied" || row["status"] == "already_applied"
}

fn failure_status(row: &Value) -> &'static str {
    if row["committed"] == true {
        return "unknown";
    }
    if row["reason"] == "Native name or comment changed" {
        "conflict"
    } else {
        "rejected"
    }
}

fn preflight_issue<'a>(
    row: &'a Value,
    seen: &mut BTreeSet<String>,
) -> Result<Option<&'a str>, EngineError> {
    if let Some(reason) = row["reason"].as_str() {
        return Ok(Some(reason));
    }
    if !seen.insert(row["source_address"].as_str().ok_or_else(protocol)?.into()) {
        return Ok(Some("Duplicate native function address"));
    }
    Ok(None)
}

fn index_of(row: &Value) -> Result<usize, EngineError> {
    usize::try_from(row["index"].as_u64().ok_or_else(protocol)?).map_err(|_| protocol())
}

fn checked_rows(
    reply: &Value,
    indices: impl Iterator<Item = usize>,
) -> Result<&[Value], EngineError> {
    let rows = reply["items"].as_array().ok_or_else(protocol)?;
    let actual = rows.iter().map(index_of).collect::<Result<Vec<_>, _>>()?;
    if !actual.into_iter().eq(indices) {
        return Err(protocol());
    }
    Ok(rows)
}

fn validate(
    project: &str,
    program: &str,
    value: &Value,
) -> Result<confidence::WriteInput, EngineError> {
    let mut args = value
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("Expected an annotation object"))?;
    if args.contains_key("program") || args.contains_key("project_id") {
        return Err(invalid("Targets belong to the batch envelope"));
    }
    args.insert("program".into(), json!(program));
    args.insert("project_id".into(), json!(project));
    confidence::parse_write(args)
}

fn reject(out: &mut Value, status: &str, reason: &str) {
    out.as_object_mut().unwrap().remove("readback_verified");
    out["status"] = json!(status);
    out["reason"] = json!(reason);
}

fn accept(out: &mut Value, status: &str, row: &Value) {
    out["status"] = json!(status);
    out["native_name"] = row["function_name"].clone();
    out["readback_verified"] = json!(true);
}

fn selector(index: usize, input: &confidence::WriteInput) -> Value {
    let mut item = json!({"index":index,"address":input.address});
    if input.confidence == confidence::Confidence::Traced {
        item["trace_reference"] = json!(input.evidence.reference);
    }
    item
}

fn prepare(
    index: usize,
    input: &confidence::WriteInput,
    row: &Value,
    out: &mut Value,
) -> Option<Value> {
    if row["applied"] == true {
        replay(input, row, out);
        return None;
    }
    if row["function_name"] != input.expected_native_name {
        reject(out, "conflict", "Expected native name differs");
        out["native_name"] = row["function_name"].clone();
        return None;
    }
    planned_or_rejected(plan(index, input, row), row, out)
}

fn planned_or_rejected(
    planned: Result<Value, EngineError>,
    row: &Value,
    out: &mut Value,
) -> Option<Value> {
    match planned {
        Ok(_) if row["completed"] == true => {
            reject(out, "rejected", "Not applied in completed batch");
            None
        }
        Ok(item) => Some(item),
        Err(error) => {
            reject(out, "rejected", &error.to_string());
            None
        }
    }
}

fn replay(input: &confidence::WriteInput, row: &Value, out: &mut Value) {
    if confidence::verify_write(input, row).is_ok() {
        accept(out, "already_applied", row);
    } else {
        reject(out, "conflict", "Previously applied annotation has changed");
    }
}

fn plan(index: usize, input: &confidence::WriteInput, row: &Value) -> Result<Value, EngineError> {
    let args = confidence::planned_write(input, row)?;
    let text = args["json_body"].as_str().ok_or_else(protocol)?;
    let body: Value = serde_json::from_str(text).map_err(|_| protocol())?;
    let mut item = selector(index, input);
    item["function_name"] = body["function_name"].clone();
    item["plate_comment"] = body["plate_comment"].clone();
    item["expected_native_name"] = json!(input.expected_native_name);
    item["previous"] = row["plate_comment"].clone();
    if let Some(proof) = body.get("trace_proof") {
        item["trace_proof"] = proof.clone();
    }
    Ok(item)
}

async fn apply(
    session: &Session<'_>,
    work: &mut Work,
    planned: &[Value],
) -> Result<Value, EngineError> {
    // Release the native worker between slices. Compare-and-set protects every entry independently.
    let mut chunks = planned.chunks(16).peekable();
    let mut receipt = Value::Null;
    while let Some(chunk) = chunks.next() {
        let last = chunks.peek().is_none();
        receipt = work.request(session, BATCH, chunk, last).await?;
        if !last {
            receipt::intermediate(&receipt)?;
        }
        work.readback(&receipt, chunk)?;
    }
    if planned.is_empty() {
        receipt = work.request(session, BATCH, &[], true).await?;
        work.readback(&receipt, &[])?;
    }
    work.verify_final(&receipt)?;
    Ok(receipt)
}

pub(super) async fn run(session: &Session<'_>, args: Args) -> Result<Value, EngineError> {
    let mut work = Work::new(&session.project, args)?;
    let lock = inflight::lock(
        &session.project,
        &work.batch.file_id,
        &work.batch.request_id,
    );
    let _guard = lock.lock().await;
    let selectors = work.selectors();
    let reply = work.request(session, READ, &selectors, false).await?;
    let planned = work.preflight(&reply)?;
    let receipt = match apply(session, &mut work, &planned).await {
        Ok(receipt) => receipt,
        Err(e) => work.failure(e),
    };
    Ok(work.finish(&session.project, &receipt))
}

impl Work {
    fn failure(&mut self, err: EngineError) -> Value {
        if matches!(
            err,
            EngineError::CallerRejected(_) | EngineError::Invalid(_)
        ) {
            for row in &mut self.results {
                if row["status"] == "pending" {
                    reject(row, "rejected", &err.to_string());
                }
            }
        }
        json!({"save_error":err.to_string()})
    }
}
